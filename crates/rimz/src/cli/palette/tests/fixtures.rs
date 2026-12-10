//! Static palette fixtures and buffer rendering helpers shared between T1's insta snapshots and
//! T3's `.ansi` frame export.

use std::path::{Path, PathBuf};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use rimz::config::ThemeConfig;
use rimz::ids::PaneId;

use crate::cli::palette::Mode;
use crate::cli::palette::launch::{LaunchDataState, LaunchSetup, Profile, Tree};
use crate::cli::palette::model::{Candidate, ChildOutcome, InputMode, PaletteState};
use crate::cli::palette::ui::{PaletteTheme, render};

const SESSION: &str = "rimz-7552";
const LONG_PROMPT: &str =
    "make the palette footer show the exact launch command, then check it against the CLI";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FixtureSize {
    L,
    S,
    M,
    B80,
    B79,
    TooSmall,
}

impl FixtureSize {
    pub(crate) const fn dimensions(self) -> (u16, u16) {
        match self {
            Self::L => (100, 30),
            Self::S => (60, 16),
            Self::M => (32, 8),
            Self::B80 => (80, 24),
            Self::B79 => (79, 24),
            Self::TooSmall => (30, 6),
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::L => "100x30",
            Self::S => "60x16",
            Self::M => "32x8",
            Self::B80 => "80x24",
            Self::B79 => "79x24",
            Self::TooSmall => "30x6",
        }
    }
}

pub(crate) struct PaletteFixture {
    pub(crate) name: &'static str,
    pub(crate) sizes: &'static [FixtureSize],
    pub(crate) build: fn() -> PaletteState,
}

pub(crate) const FIXTURES: &[PaletteFixture] = &[
    PaletteFixture {
        name: "agents.populated",
        sizes: &[
            FixtureSize::L,
            FixtureSize::S,
            FixtureSize::M,
            FixtureSize::B80,
            FixtureSize::B79,
        ],
        build: build_agents_populated,
    },
    PaletteFixture {
        name: "agents.filtered",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_agents_filtered,
    },
    PaletteFixture {
        name: "agents.hidden-field",
        sizes: &[FixtureSize::L],
        build: build_agents_hidden_field,
    },
    PaletteFixture {
        name: "agents.nav",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_agents_nav,
    },
    PaletteFixture {
        name: "agents.nav-filtered",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_agents_nav_filtered,
    },
    PaletteFixture {
        name: "agents.scrolled",
        sizes: &[FixtureSize::L],
        build: build_agents_scrolled,
    },
    PaletteFixture {
        name: "agents.paneless-child",
        sizes: &[FixtureSize::S],
        build: build_agents_paneless_child,
    },
    PaletteFixture {
        name: "agents.process",
        sizes: &[FixtureSize::S],
        build: build_agents_process,
    },
    PaletteFixture {
        name: "agents.no-match",
        sizes: &[FixtureSize::L],
        build: build_agents_no_match,
    },
    PaletteFixture {
        name: "agents.empty",
        sizes: &[FixtureSize::L],
        build: build_agents_empty,
    },
    PaletteFixture {
        name: "agents.unpublished",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_agents_unpublished,
    },
    PaletteFixture {
        name: "agents.read-error",
        sizes: &[FixtureSize::S],
        build: build_agents_read_error,
    },
    PaletteFixture {
        name: "worktrees.list",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_worktrees_list,
    },
    PaletteFixture {
        name: "commands.target",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::M],
        build: build_commands_target,
    },
    PaletteFixture {
        name: "commands.no-target",
        sizes: &[FixtureSize::L],
        build: build_commands_no_target,
    },
    PaletteFixture {
        name: "commands.filtered",
        sizes: &[FixtureSize::L],
        build: build_commands_filtered,
    },
    PaletteFixture {
        name: "commands.act-failed",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_commands_act_failed,
    },
    PaletteFixture {
        name: "commands.read-error",
        sizes: &[FixtureSize::L],
        build: build_commands_read_error,
    },
    PaletteFixture {
        name: "commands.nav",
        sizes: &[FixtureSize::S],
        build: build_commands_nav,
    },
    PaletteFixture {
        name: "new.loading",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_new_loading,
    },
    PaletteFixture {
        name: "new.loading-slow",
        sizes: &[FixtureSize::L],
        build: build_new_loading_slow,
    },
    PaletteFixture {
        name: "new.profiles",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::M],
        build: build_new_profiles,
    },
    PaletteFixture {
        name: "new.filtered",
        sizes: &[FixtureSize::L],
        build: build_new_filtered,
    },
    PaletteFixture {
        name: "new.desc-match",
        sizes: &[FixtureSize::L],
        build: build_new_desc_match,
    },
    PaletteFixture {
        name: "new.nav",
        sizes: &[FixtureSize::L],
        build: build_new_nav,
    },
    PaletteFixture {
        name: "new.no-match",
        sizes: &[FixtureSize::L],
        build: build_new_no_match,
    },
    PaletteFixture {
        name: "new.no-room",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_new_no_room,
    },
    PaletteFixture {
        name: "new.config-error",
        sizes: &[FixtureSize::S],
        build: build_new_config_error,
    },
    PaletteFixture {
        name: "new.where",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::M],
        build: build_new_where,
    },
    PaletteFixture {
        name: "new.where-nav",
        sizes: &[FixtureSize::S],
        build: build_new_where_nav,
    },
    PaletteFixture {
        name: "new.where-new-worktree",
        sizes: &[FixtureSize::L],
        build: build_new_where_new_worktree,
    },
    PaletteFixture {
        name: "new.name",
        sizes: &[FixtureSize::L],
        build: build_new_name,
    },
    PaletteFixture {
        name: "new.name-invalid",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_new_name_invalid,
    },
    PaletteFixture {
        name: "new.prompt",
        sizes: &[FixtureSize::L, FixtureSize::S],
        build: build_new_prompt,
    },
    PaletteFixture {
        name: "too-small",
        sizes: &[FixtureSize::TooSmall],
        build: build_agents_populated,
    },
];

/// Renders one fixture from [`FIXTURES`] at `size` into a ratatui `Buffer` using the default theme
/// (either colour or no-colour). Shared with T3's `.ansi` exporter.
pub(crate) fn render_fixture_buffer(
    fixture: &PaletteFixture,
    size: FixtureSize,
    no_color: bool,
) -> Buffer {
    let mut state = (fixture.build)();
    let (width, height) = size.dimensions();
    render_state_buffer(&mut state, width, height, no_color)
}

pub(crate) fn render_state_buffer(
    state: &mut PaletteState,
    width: u16,
    height: u16,
    no_color: bool,
) -> Buffer {
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, no_color);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render(frame, state, &theme)).unwrap();
    terminal.backend().buffer().clone()
}

pub(crate) fn buffer_text(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| {
            let mut line = String::new();
            for x in 0..buffer.area.width {
                line.push_str(buffer[(x, y)].symbol());
            }
            line.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn fixture_ansi_filename(fixture: &PaletteFixture, size: FixtureSize) -> String {
    format!("palette-{}@{}.ansi", fixture.name, size.label())
}

/// Export every fixture in [`FIXTURES`] across its pinned sizes using the default
/// colour theme, writing `palette-<fixture>@<size>.ansi` into `dir` through
/// [`rimz::tui::write_buffer_line_ansi`].
pub(crate) fn export_fixture_ansi_frames(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let mut written = Vec::new();
    for item in FIXTURES {
        for &size in item.sizes {
            let buffer = render_fixture_buffer(item, size, false);
            let mut ansi = Vec::new();
            rimz::tui::write_buffer_line_ansi(&mut ansi, &buffer)?;
            let path = dir.join(fixture_ansi_filename(item, size));
            std::fs::write(&path, ansi)?;
            written.push(path);
        }
    }
    Ok(written)
}

fn pane(num: u32) -> PaneId {
    PaneId::from_parts(rimz::MuxName::Tmux, format!("%{num}"))
}

#[expect(clippy::too_many_arguments, reason = "compact static fixture builder")]
fn agent_card(
    num: u32,
    handle: &str,
    kind: &str,
    status: &str,
    desc: &str,
    worktree: &str,
    pr: Option<u64>,
    root_lane: bool,
) -> Candidate {
    let group_key = if root_lane {
        "root".to_owned()
    } else {
        format!("channel:{worktree}")
    };
    let checkout = if root_lane {
        PathBuf::from("/workspace/main")
    } else {
        PathBuf::from(format!("/workspace/worktrees/{worktree}"))
    };
    Candidate {
        id: format!("card-{num}"),
        pane: Some(pane(num)),
        target: format!("{handle}#{worktree}"),
        agent: true,
        compact: true,
        label: handle.to_owned(),
        name: String::new(),
        kind: kind.to_owned(),
        status: status.to_owned(),
        description: desc.to_owned(),
        worktree: worktree.to_owned(),
        branch: worktree.to_owned(),
        pr,
        group_key,
        root_lane,
        checkout: Some(checkout),
    }
}

fn room16() -> Vec<Candidate> {
    vec![
        agent_card(
            1,
            "@ux-palette-r1",
            "claude",
            "running",
            "palette UX round 1",
            "main",
            None,
            true,
        ),
        agent_card(
            2,
            "@level-kernel",
            "claude",
            "running",
            "palette overhaul",
            "main",
            None,
            true,
        ),
        agent_card(
            3,
            "@sure-vista",
            "codex",
            "success",
            "m2 anchors",
            "main",
            None,
            true,
        ),
        agent_card(
            4,
            "@even-glyph",
            "codex",
            "success",
            "m1 anchors",
            "main",
            None,
            true,
        ),
        agent_card(
            5,
            "@early-flare",
            "claude",
            "success",
            "palette pop-up brief",
            "main",
            None,
            true,
        ),
        agent_card(
            6,
            "@simple-trace",
            "codex",
            "success",
            "palette launch feasibility",
            "main",
            None,
            true,
        ),
        agent_card(
            7,
            "@prompt-mirror",
            "claude",
            "success",
            "palette capture + latency",
            "main",
            None,
            true,
        ),
        agent_card(
            8,
            "@novel-cobalt",
            "codex",
            "success",
            "palette find/commands feasibility",
            "main",
            None,
            true,
        ),
        agent_card(
            9,
            "@tidy-valley",
            "claude",
            "running",
            "cli engine debt",
            "engine-dedup",
            None,
            false,
        ),
        agent_card(
            10,
            "@witty-lens",
            "claude",
            "running",
            "adapter model facts",
            "account-facts",
            None,
            false,
        ),
        agent_card(
            11,
            "@open-river",
            "claude",
            "idle",
            "stage the file split",
            "stage-file",
            Some(2146),
            false,
        ),
        agent_card(
            12,
            "@deft-forge",
            "codex",
            "idle",
            "ralph schema",
            "main",
            None,
            true,
        ),
        agent_card(
            13,
            "@hardy-badge",
            "codex",
            "idle",
            "ralph usable",
            "main",
            None,
            true,
        ),
        agent_card(
            14,
            "@round-brook",
            "codex",
            "idle",
            "ralph coverage",
            "compact-strand",
            Some(2149),
            false,
        ),
        agent_card(
            15,
            "@bold-sprout",
            "codex",
            "success",
            "emit flake repro",
            "emit-flake",
            Some(2144),
            false,
        ),
        Candidate {
            id: "proc-16".to_owned(),
            pane: Some(pane(16)),
            target: "tmux:%16".to_owned(),
            agent: false,
            compact: false,
            label: "sh".to_owned(),
            name: String::new(),
            kind: String::new(),
            status: "idle".to_owned(),
            description: String::new(),
            worktree: "main".to_owned(),
            branch: "main".to_owned(),
            pr: None,
            group_key: "root".to_owned(),
            root_lane: true,
            checkout: Some(PathBuf::from("/workspace/main")),
        },
    ]
}

fn room31() -> Vec<Candidate> {
    let mut cards = room16();
    let seeded = [
        ("@calm-otter", "claude", "running", "seeded card 16"),
        ("@quick-fern", "codex", "idle", "seeded card 17"),
        ("@mild-heron", "claude", "idle", "seeded card 18"),
        ("@bright-moss", "codex", "running", "seeded card 19"),
        ("@lean-quartz", "claude", "idle", "seeded card 20"),
        ("@soft-ember", "codex", "idle", "seeded card 21"),
        ("@keen-slate", "claude", "running", "seeded card 22"),
        ("@warm-cedar", "codex", "idle", "seeded card 23"),
        ("@pale-cobalt", "claude", "idle", "seeded card 24"),
        ("@true-lark", "codex", "running", "seeded card 25"),
        ("@dry-thistle", "claude", "idle", "seeded card 26"),
        ("@wide-gale", "codex", "idle", "seeded card 27"),
        ("@fair-pine", "claude", "running", "seeded card 28"),
        ("@neat-wren", "codex", "idle", "seeded card 29"),
        ("@crisp-lynx", "claude", "idle", "seeded card 30"),
    ];
    for (idx, (handle, kind, status, desc)) in seeded.into_iter().enumerate() {
        cards.push(agent_card(
            17 + idx as u32,
            handle,
            kind,
            status,
            desc,
            "main",
            None,
            true,
        ));
    }
    cards
}

fn room16_with_child() -> Vec<Candidate> {
    let mut cards = room16();
    let child = Candidate {
        id: "0b7d93c1-4e5a-4c1f-9d2e-6a8f1c2b3d4e".to_owned(),
        pane: None,
        target: "@0b7d93c1-4e5a-4c1f-9d2e-6a8f1c2b3d4e".to_owned(),
        agent: true,
        compact: false,
        label: "explore-1".to_owned(),
        name: "explore-1".to_owned(),
        kind: "claude".to_owned(),
        status: "success".to_owned(),
        description: "map sidebar consumers".to_owned(),
        worktree: "main".to_owned(),
        branch: "main".to_owned(),
        pr: None,
        group_key: "root".to_owned(),
        root_lane: true,
        checkout: Some(PathBuf::from("/workspace/main")),
    };
    cards.insert(10, child);
    cards
}

fn profile(name: &str, kind: &str, model: &str, effort: &str, description: &str) -> Profile {
    let brand_kind = (!kind.is_empty() && kind != "command").then(|| kind.to_owned());
    Profile {
        name: name.to_owned(),
        kind: kind.to_owned(),
        brand_kind,
        model: model.to_owned(),
        effort: effort.to_owned(),
        description: description.to_owned(),
    }
}

fn profiles39() -> Vec<Profile> {
    vec![
        profile(
            "antigravity",
            "antigravity",
            "",
            "",
            "Antigravity default session.",
        ),
        profile(
            "architect",
            "claude",
            "opus",
            "xhigh",
            "Plans system architecture and reviews cross-cutting boundaries.",
        ),
        profile(
            "astra",
            "codex",
            "astra",
            "high",
            "Codex senior model for deep edits.",
        ),
        profile(
            "brainstormer",
            "claude",
            "opus",
            "high",
            "Talks a fuzzy problem, hunch, or direction through with the user, arguing its own view, until they can say what they want and what to do next. For a question not yet a defined problem or task.",
        ),
        profile(
            "carbon",
            "antigravity",
            "gemini-4-carbon",
            "medium",
            "Hard, long-horizon engineering and reasoning.",
        ),
        profile("claude", "claude", "", "", "Claude Code default session."),
        profile(
            "coder",
            "claude",
            "fable",
            "high",
            "Plans or takes a plan, delegates implementation to subagents, and reviews and gates the diff. For one change beyond one window or needing a plan.",
        ),
        profile(
            "coder-slim",
            "antigravity",
            "neon",
            "xhigh",
            "Fast single-window implementation.",
        ),
        profile("codex", "codex", "", "", "Codex default session."),
        profile(
            "conductor",
            "antigravity",
            "neon",
            "high",
            "Designs, writes, or fixes RimZ schedules (cron or condition loop tasks) and workflows (workflow.js, step prompts, checks, and replay tests).",
        ),
        profile(
            "debugger",
            "claude",
            "opus",
            "high",
            "Investigates crashes, regressions, and flakes.",
        ),
        profile(
            "deepseek-flash",
            "opencode",
            "deepseek-v4.1-flash",
            "",
            "Fast OpenCode profile.",
        ),
        profile(
            "documenter",
            "claude",
            "opus",
            "high",
            "Writes and sweeps docs against shipped code.",
        ),
        profile(
            "fable",
            "claude",
            "fable",
            "medium",
            "Claude Fable profile.",
        ),
        profile(
            "haiku",
            "claude",
            "haiku",
            "xhigh",
            "Fast intern-tier Claude profile.",
        ),
        profile(
            "hydrogen",
            "antigravity",
            "gemini-4-hydrogen",
            "xhigh",
            "Fast everyday direct tasks.",
        ),
        profile(
            "luna",
            "codex",
            "luna",
            "xhigh",
            "Fast intern-tier Codex profile.",
        ),
        profile(
            "neon",
            "antigravity",
            "gemini-4-neon",
            "high",
            "Antigravity Neon profile.",
        ),
        profile("opencode", "opencode", "", "", "OpenCode default session."),
        profile(
            "opus",
            "claude",
            "opus[1m]",
            "medium",
            "Long-context Claude Opus profile.",
        ),
        profile(
            "perf",
            "antigravity",
            "neon",
            "xhigh",
            "Profiles latency and memory hot paths.",
        ),
        profile("pi", "pi", "", "", "Pi coding agent."),
        profile(
            "planner",
            "claude",
            "fable",
            "high",
            "Produces implementation plans with clear seams.",
        ),
        profile(
            "prompter",
            "antigravity",
            "neon",
            "high",
            "Crafts and audits agent prompts.",
        ),
        profile("qoder", "qoder", "", "", "Qoder default session."),
        profile(
            "refactor",
            "claude",
            "opus",
            "high",
            "Cleans structural debt while preserving behaviour.",
        ),
        profile(
            "researcher",
            "claude",
            "opus",
            "medium",
            "Maps subsystems and traces root causes.",
        ),
        profile(
            "reviewer",
            "codex",
            "astra",
            "high",
            "Reviews diffs for bugs, edge cases, and regressions.",
        ),
        profile(
            "security",
            "claude",
            "opus",
            "xhigh",
            "Audits trust boundaries and sandboxing.",
        ),
        profile("sol", "codex", "sol", "high", "Junior-tier Codex profile."),
        profile(
            "sonnet",
            "claude",
            "sonnet",
            "high",
            "Junior-tier Claude profile.",
        ),
        profile(
            "sprint",
            "antigravity",
            "neon",
            "medium",
            "Quick scoped fixes.",
        ),
        profile(
            "strategist",
            "claude",
            "fable",
            "high",
            "Evaluates tradeoffs across milestones.",
        ),
        profile(
            "terra",
            "codex",
            "terra",
            "medium",
            "Previous-generation Codex profile.",
        ),
        profile(
            "tester",
            "codex",
            "sol",
            "high",
            "Writes regression and integration tests.",
        ),
        profile(
            "triage",
            "claude",
            "haiku",
            "medium",
            "Categorizes issues and incoming reports.",
        ),
        profile(
            "ui",
            "antigravity",
            "neon",
            "high",
            "Designs terminal UI frames and layouts.",
        ),
        profile(
            "verifier",
            "codex",
            "astra",
            "medium",
            "Runs gates and verifies invariants.",
        ),
        profile(
            "writer",
            "claude",
            "sonnet",
            "medium",
            "Drafts release notes and guides.",
        ),
    ]
}

fn places8(new_worktree: bool) -> LaunchSetup {
    let tree = |name: &str| Tree {
        name: name.to_owned(),
        path: PathBuf::from(format!("/workspace/worktrees/{name}")),
        branch: name.to_owned(),
    };
    LaunchSetup {
        profiles: profiles39(),
        root: PathBuf::from("/workspace/main"),
        trees: Some(vec![
            tree("engine-dedup"),
            tree("account-facts"),
            tree("compact-strand"),
            tree("emit-flake"),
            tree("stage-file"),
            tree("palette-misc"),
        ]),
        new_worktree,
    }
}

fn select_label(state: &mut PaletteState, label: &str) {
    let entries = state.entries();
    let idx = entries
        .iter()
        .position(|entry| entry.label == label)
        .unwrap_or_else(|| panic!("fixture label {label:?} not found"));
    state.selected = idx;
}

fn press_enter(state: &mut PaletteState) {
    state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10);
}

fn type_chars(state: &mut PaletteState, text: &str) {
    for ch in text.chars() {
        state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
}

fn build_agents_populated() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh(room16(), true);
    state.selected = 1; // @level-kernel
    state
}

fn build_agents_filtered() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh(room16(), true);
    state.set_query("palette".to_owned());
    state
}

fn build_agents_hidden_field() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh(room16(), true);
    state.set_query("engine".to_owned());
    state
}

fn build_agents_nav() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh(room16(), true);
    state.selected = 4; // @early-flare
    state.input_mode = InputMode::Navigating;
    state
}

fn build_agents_nav_filtered() -> PaletteState {
    let mut state = build_agents_filtered();
    state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10);
    state
}

fn build_agents_scrolled() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh(room31(), true);
    select_label(&mut state, "@fair-pine");
    state.scroll = 4;
    state
}

fn build_agents_paneless_child() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh(room16_with_child(), true);
    select_label(&mut state, "explore-1");
    state
}

fn build_agents_process() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh(room16(), true);
    state.set_query("sh".to_owned());
    state
}

fn build_agents_no_match() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh(room16(), true);
    state.set_query("zzq".to_owned());
    state
}

fn build_agents_empty() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, None, SESSION);
    state.refresh(Vec::new(), true);
    state
}

fn build_agents_unpublished() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, None, SESSION);
    state.refresh(Vec::new(), false);
    state
}

fn build_agents_read_error() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, None, SESSION);
    state.set_read_error(
        "reading the room: snapshots/latest.json: unexpected end of file at line 1 column 4096"
            .to_owned(),
    );
    state
}

fn build_worktrees_list() -> PaletteState {
    let mut state = PaletteState::new(Mode::Worktrees, Some(pane(1)), SESSION);
    state.refresh(room16(), true);
    select_label(&mut state, "#stage-file");
    state
}

fn build_commands_target() -> PaletteState {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), SESSION);
    state.refresh(room16(), true);
    select_label(&mut state, "agents restart");
    state
}

fn build_commands_no_target() -> PaletteState {
    let mut state = PaletteState::new(Mode::Commands, None, SESSION);
    state.refresh(room16(), true);
    select_label(&mut state, "doctor");
    state
}

fn build_commands_filtered() -> PaletteState {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), SESSION);
    state.refresh(room16(), true);
    state.set_query(">st".to_owned());
    state
}

fn build_commands_act_failed() -> PaletteState {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), SESSION);
    state.refresh(room16(), true);
    select_label(&mut state, "agents compact");
    state.activate(|_| {
        ChildOutcome::Failure("exit status: 1: agent pane did not accept compact".to_owned())
    });
    state
}

fn build_commands_read_error() -> PaletteState {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), SESSION);
    state.refresh(room16(), true);
    select_label(&mut state, "sidebar slot 4");
    state.set_read_error(
        "reading the room: snapshots/latest.json: unexpected end of file at line 1 column 4096"
            .to_owned(),
    );
    state
}

fn build_commands_nav() -> PaletteState {
    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), SESSION);
    state.refresh(room16(), true);
    select_label(&mut state, "pane capture");
    state.input_mode = InputMode::Navigating;
    state
}

fn build_new_loading() -> PaletteState {
    PaletteState::new(Mode::New, Some(pane(1)), SESSION)
}

fn build_new_loading_slow() -> PaletteState {
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), SESSION);
    state.set_query("+brain".to_owned());
    state.mark_launch_loading_slow();
    state
}

fn ready_new(new_worktree: bool) -> PaletteState {
    let mut state =
        PaletteState::new(Mode::New, Some(pane(1)), SESSION).with_launch(places8(new_worktree));
    state.refresh(room16(), true);
    state
}

fn build_new_profiles() -> PaletteState {
    let mut state = ready_new(false);
    select_label(&mut state, "brainstormer");
    state
}

fn build_new_filtered() -> PaletteState {
    let mut state = ready_new(false);
    state.set_query("+brain".to_owned());
    state
}

fn build_new_desc_match() -> PaletteState {
    let mut state = ready_new(false);
    state.set_query("+cron".to_owned());
    state
}

fn build_new_nav() -> PaletteState {
    let mut state = ready_new(false);
    select_label(&mut state, "coder");
    state.input_mode = InputMode::Navigating;
    state
}

fn build_new_no_match() -> PaletteState {
    let mut state = ready_new(false);
    state.set_query("+brainstromer".to_owned());
    state
}

fn build_new_no_room() -> PaletteState {
    PaletteState::new(Mode::New, None, SESSION).with_launch_state(LaunchDataState::NoLiveRoom(
        format!(
            "no live RimZ room `{SESSION}`; run `rimz start` first or enter one with `rimz attach`"
        ),
    ))
}

fn build_new_config_error() -> PaletteState {
    PaletteState::new(Mode::New, None, SESSION).with_launch_state(LaunchDataState::ConfigError(
        "loading machine config: ~/.rimz/config.toml: TOML parse error at line 12, column 9: invalid string".to_owned(),
    ))
}

fn build_new_where() -> PaletteState {
    let mut state = build_new_profiles();
    press_enter(&mut state);
    select_label(&mut state, "engine-dedup");
    state
}

fn build_new_where_nav() -> PaletteState {
    let mut state = build_new_where();
    state.input_mode = InputMode::Navigating;
    state
}

fn build_new_where_new_worktree() -> PaletteState {
    let mut state = ready_new(true);
    select_label(&mut state, "brainstormer");
    press_enter(&mut state);
    state
}

fn build_new_name() -> PaletteState {
    let mut state = build_new_where_new_worktree();
    press_enter(&mut state);
    type_chars(&mut state, "palette-m");
    state
}

fn build_new_name_invalid() -> PaletteState {
    let mut state = build_new_where_new_worktree();
    press_enter(&mut state);
    type_chars(&mut state, "engine-dedup");
    state
}

fn build_new_prompt() -> PaletteState {
    let mut state = build_new_where();
    press_enter(&mut state);
    type_chars(&mut state, LONG_PROMPT);
    state
}
