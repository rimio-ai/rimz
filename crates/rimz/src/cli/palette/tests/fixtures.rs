use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use rimz::agents::definition::{PermissionMode, SkippedPresetField};
use rimz::agents::{ModelCatalog, TierSkipReason};
use rimz::config::{CombinationFields, CombinationKey, MachineConfig, ThemeConfig};
use rimz::harness::plan::{CachedAccountStatus, LaunchFinalizeWarning};
use rimz::harness::spec::TuningSource;
use rimz::ids::{AgentKind, LoginKey, PaneId, WorkspaceId};
use rimz::launch_history::{self, LaunchOrigin};
use rimz::worktree::WorktreeClass;
use rimz::{RuntimePaths, StatePaths};
use serde::{Deserialize, Serialize};

use crate::cli::agents_cmd::draft::{
    AccountLayer, DraftParse, LaunchDraft, PreviewAccount, PreviewContext, PreviewError,
    PreviewFast, PreviewFastState, PreviewMode, PreviewWarning, ResolutionPreview,
};
use crate::cli::palette::launch::{FoldedHistory, LaunchDataState, LaunchSetup, Profile, Tree};
use crate::cli::palette::model::{
    Candidate, ChildOutcome, InputMode, KeyOutcome, LaunchChildOutcome, PaletteState,
    PreviewApplyOutcome, RevalidationDecision,
};
use crate::cli::palette::new_draft::{PreviewOutcome, PreviewResult};
use crate::cli::palette::plan::ExplainPlan;
use crate::cli::palette::ui::{PaletteTheme, render};
use crate::cli::palette::{Mode, prepare_repeat};

const SESSION: &str = "rimz-7552";
const ISOLATED_FIXTURE_ENV: &str = "RIMZ_TEST_PALETTE_FIXTURE";
const ISOLATED_SIZE_ENV: &str = "RIMZ_TEST_PALETTE_SIZE";
const ISOLATED_NO_COLOR_ENV: &str = "RIMZ_TEST_PALETTE_NO_COLOR";
const ISOLATED_OUT_ENV: &str = "RIMZ_TEST_PALETTE_OUT";
const ISOLATED_HOME_MARKER_ENV: &str = "RIMZ_TEST_PALETTE_ISOLATED_HOME";

pub(crate) fn fixture_now() -> Timestamp {
    "2026-06-15T12:00:00Z"
        .parse()
        .expect("static fixture timestamp")
}

fn hours_ago(hours: i64) -> Timestamp {
    fixture_now()
        .checked_sub(SignedDuration::from_hours(hours))
        .expect("fixture timestamp arithmetic")
}

fn minutes_ago(minutes: i64) -> Timestamp {
    fixture_now()
        .checked_sub(SignedDuration::from_mins(minutes))
        .expect("fixture timestamp arithmetic")
}

pub(crate) fn fixture_catalog() -> ModelCatalog {
    static CATALOG: LazyLock<ModelCatalog> = LazyLock::new(|| {
        let dir = tempfile::tempdir().expect("tempdir for fixture catalog");
        let paths = RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
            .expect("runtime paths for fixture catalog");
        let mut config = MachineConfig::default();
        const FIXTURE_TIERS_TOML: &str = "\
routing = \"fallback\"
intern = [\"luna\", \"haiku\"]
junior = [\"sol\", \"sonnet\"]
senior = [\"opus\", \"astra\"]
principal = [\"fable\"]
";
        config.tiers = toml::from_str(FIXTURE_TIERS_TOML).expect("static fixture tiers");
        for item in profiles39() {
            let mut toml_text = format!("agent = {:?}\n", item.kind);
            if !item.model.is_empty() {
                toml_text.push_str(&format!("model = {:?}\n", item.model));
            }
            if !item.effort.is_empty() {
                toml_text.push_str(&format!("effort = {:?}\n", item.effort));
            }
            if !item.description.is_empty() {
                toml_text.push_str(&format!("description = {:?}\n", item.description));
            }
            if let Ok(parsed) = toml::from_str::<rimz::config::Profile>(&toml_text) {
                config.agents.profiles.0.insert(item.name, parsed);
            }
        }
        ModelCatalog::build(&config, &paths, |_| None)
    });
    CATALOG.clone()
}

pub(crate) fn assert_isolated_test_home() {
    assert!(
        std::env::var_os(ISOLATED_HOME_MARKER_ENV).is_some()
            && std::env::var_os("RIMZ_HOME").is_some(),
        "history fixture must run inside an isolated test home, never against the real home"
    );
}

pub(crate) fn run_isolated_test_case(test_name: &str, case_env: &str, case: &str) {
    let tmp = tempfile::tempdir().expect("isolated home tempdir");
    let rimz_home = tmp.path().join(".rimz");
    std::fs::create_dir_all(&rimz_home).expect("create isolated .rimz dir");
    let exe = std::env::current_exe().expect("test executable path");
    let output = Command::new(exe)
        .args(["--exact", test_name, "--nocapture"])
        .env("HOME", tmp.path())
        .env("RIMZ_HOME", &rimz_home)
        .env_remove("RIMZ_UNIT_TEST_RIMZ_HOME")
        .env(ISOLATED_HOME_MARKER_ENV, "1")
        .env(case_env, case)
        .output()
        .expect("spawn isolated test case");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "isolated test {test_name} ({case}) failed: status={}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
}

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

    fn from_label(label: &str) -> Self {
        match label {
            "100x30" => Self::L,
            "60x16" => Self::S,
            "32x8" => Self::M,
            "80x24" => Self::B80,
            "79x24" => Self::B79,
            "30x6" => Self::TooSmall,
            other => panic!("unknown fixture size label {other:?}"),
        }
    }
}

pub(crate) struct PaletteFixture {
    pub(crate) name: &'static str,
    pub(crate) sizes: &'static [FixtureSize],
    pub(crate) isolated_home: bool,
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
        isolated_home: false,
        build: build_agents_populated,
    },
    PaletteFixture {
        name: "agents.filtered",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_agents_filtered,
    },
    PaletteFixture {
        name: "agents.hidden-field",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_hidden_field,
    },
    PaletteFixture {
        name: "agents.nav",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_agents_nav,
    },
    PaletteFixture {
        name: "agents.nav-filtered",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_agents_nav_filtered,
    },
    PaletteFixture {
        name: "agents.scrolled",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_scrolled,
    },
    PaletteFixture {
        name: "agents.paneless-child",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_paneless_child,
    },
    PaletteFixture {
        name: "agents.process",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_process,
    },
    PaletteFixture {
        name: "agents.no-match",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_no_match,
    },
    PaletteFixture {
        name: "agents.empty",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_empty,
    },
    PaletteFixture {
        name: "agents.unpublished",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_agents_unpublished,
    },
    PaletteFixture {
        name: "agents.read-error",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_read_error,
    },
    PaletteFixture {
        name: "worktrees.list",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_worktrees_list,
    },
    PaletteFixture {
        name: "commands.target",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::M],
        isolated_home: false,
        build: build_commands_target,
    },
    PaletteFixture {
        name: "commands.no-target",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_commands_no_target,
    },
    PaletteFixture {
        name: "commands.filtered",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_commands_filtered,
    },
    PaletteFixture {
        name: "commands.act-failed",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_commands_act_failed,
    },
    PaletteFixture {
        name: "commands.read-error",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_commands_read_error,
    },
    PaletteFixture {
        name: "commands.nav",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_nav,
    },
    PaletteFixture {
        name: "new.loading",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_loading,
    },
    PaletteFixture {
        name: "new.loading-slow",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_loading_slow,
    },
    PaletteFixture {
        name: "new.recents",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::M],
        isolated_home: true,
        build: build_new_recents,
    },
    PaletteFixture {
        name: "new.recents-filtered",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_new_recents_filtered,
    },
    PaletteFixture {
        name: "new.recent-selected-moved",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_new_recent_selected_moved,
    },
    PaletteFixture {
        name: "new.first-use",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_first_use,
    },
    PaletteFixture {
        name: "new.profiles",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::M],
        isolated_home: false,
        build: build_new_profiles,
    },
    PaletteFixture {
        name: "new.filter-word",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_new_filter_word,
    },
    PaletteFixture {
        name: "new.typed",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_new_typed,
    },
    PaletteFixture {
        name: "new.typed-prompt-word",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_typed_prompt_word,
    },
    PaletteFixture {
        name: "new.draft-pending",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_draft_pending,
    },
    PaletteFixture {
        name: "new.draft-flag-prefix",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_new_draft_flag_prefix,
    },
    PaletteFixture {
        name: "new.draft-flag-prefix-mid",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_draft_flag_prefix_mid,
    },
    PaletteFixture {
        name: "new.draft-invalid",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_draft_invalid,
    },
    PaletteFixture {
        name: "new.draft-conflict",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_draft_conflict,
    },
    PaletteFixture {
        name: "new.draft-refused",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_draft_refused,
    },
    PaletteFixture {
        name: "new.draft-two-words",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_draft_two_words,
    },
    PaletteFixture {
        name: "new.model-unknown",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_model_unknown,
    },
    PaletteFixture {
        name: "new.picker-model",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::M],
        isolated_home: false,
        build: build_new_picker_model,
    },
    PaletteFixture {
        name: "new.picker-model-nav",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_picker_model_nav,
    },
    PaletteFixture {
        name: "new.picker-model-filtered",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_picker_model_filtered,
    },
    PaletteFixture {
        name: "new.picker-model-alias",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_picker_model_alias,
    },
    PaletteFixture {
        name: "new.picker-model-unknown",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_picker_model_unknown,
    },
    PaletteFixture {
        name: "new.picker-model-no-model-profile",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_picker_model_no_model_profile,
    },
    PaletteFixture {
        name: "new.picker-model-variant",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_picker_model_variant,
    },
    PaletteFixture {
        name: "new.picker-effort",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_picker_effort,
    },
    PaletteFixture {
        name: "new.picker-effort-resolved",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_picker_effort_resolved,
    },
    PaletteFixture {
        name: "new.picker-effort-unchecked",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_picker_effort_unchecked,
    },
    PaletteFixture {
        name: "new.picker-effort-typed",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_picker_effort_typed,
    },
    PaletteFixture {
        name: "new.effort-none",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_effort_none,
    },
    PaletteFixture {
        name: "new.effort-dropped",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_new_effort_dropped,
    },
    PaletteFixture {
        name: "new.effort-unchecked-miss",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_effort_unchecked_miss,
    },
    PaletteFixture {
        name: "new.where",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::M],
        isolated_home: false,
        build: build_new_where,
    },
    PaletteFixture {
        name: "new.where-nav",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_where_nav,
    },
    PaletteFixture {
        name: "new.where-new-worktree",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_where_new_worktree,
    },
    PaletteFixture {
        name: "new.where-named",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_where_named,
    },
    PaletteFixture {
        name: "new.where-name-invalid",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_where_name_invalid,
    },
    PaletteFixture {
        name: "new.picker-open",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_picker_open,
    },
    PaletteFixture {
        name: "new.picker-open-no-pane",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_picker_open_no_pane,
    },
    PaletteFixture {
        name: "new.picker-mode",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_picker_mode,
    },
    PaletteFixture {
        name: "new.agent-name",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_agent_name,
    },
    PaletteFixture {
        name: "new.agent-name-invalid",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_agent_name_invalid,
    },
    PaletteFixture {
        name: "new.prompt",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_prompt,
    },
    PaletteFixture {
        name: "new.also",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_also,
    },
    PaletteFixture {
        name: "new.new-pane-refused",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_new_pane_refused,
    },
    PaletteFixture {
        name: "new.seed-new-worktree",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_new_seed_new_worktree,
    },
    PaletteFixture {
        name: "new.filtered",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_filtered,
    },
    PaletteFixture {
        name: "new.desc-match",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_desc_match,
    },
    PaletteFixture {
        name: "new.nav",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_new_nav,
    },
    PaletteFixture {
        name: "new.no-match",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_no_match,
    },
    PaletteFixture {
        name: "new.no-room",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_no_room,
    },
    PaletteFixture {
        name: "new.config-error",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_config_error,
    },
    PaletteFixture {
        name: "new.pinned",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_new_pinned,
    },
    PaletteFixture {
        name: "new.forgot",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_new_forgot,
    },
    PaletteFixture {
        name: "new.pin-skipped",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_new_pin_skipped,
    },
    PaletteFixture {
        name: "new.history-unreadable",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_new_history_unreadable,
    },
    PaletteFixture {
        name: "new.launching",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_new_launching,
    },
    PaletteFixture {
        name: "new.launch-failed",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_new_launch_failed,
    },
    PaletteFixture {
        name: "new.launch-name-taken",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_launch_name_taken,
    },
    PaletteFixture {
        name: "new.launch-needs-answer",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_new_launch_needs_answer,
    },
    PaletteFixture {
        name: "new.launch-root-differs",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_new_launch_root_differs,
    },
    PaletteFixture {
        name: "new.repeat-none",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_new_repeat_none,
    },
    PaletteFixture {
        name: "new.repeat-failed",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_new_repeat_failed,
    },
    PaletteFixture {
        name: "preview_fresh_mode_warning",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_preview_fresh_mode_warning,
    },
    PaletteFixture {
        name: "preview_resolving",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_preview_resolving,
    },
    PaletteFixture {
        name: "preview_tier_moves_provider",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_preview_tier_moves_provider,
    },
    PaletteFixture {
        name: "preview_account_logged_out",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_preview_account_logged_out,
    },
    PaletteFixture {
        name: "preview_refused",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_preview_refused,
    },
    PaletteFixture {
        name: "preview_error",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_preview_error,
    },
    PaletteFixture {
        name: "preview_draft_not_ready",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_preview_draft_not_ready,
    },
    PaletteFixture {
        name: "new.where-not-managed",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_new_where_not_managed,
    },
    PaletteFixture {
        name: "enter_checking",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_enter_checking,
    },
    PaletteFixture {
        name: "enter_new_warning",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_enter_new_warning,
    },
    PaletteFixture {
        name: "plan_view",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_plan_view,
    },
    PaletteFixture {
        name: "plan_view_loading",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_plan_view_loading,
    },
    PaletteFixture {
        name: "plan_view_error",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_plan_view_error,
    },
    PaletteFixture {
        name: "too-small",
        sizes: &[FixtureSize::TooSmall],
        isolated_home: false,
        build: build_agents_populated,
    },
];

#[derive(Serialize, Deserialize)]
enum WireColor {
    Reset,
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    Gray,
    DarkGray,
    LightRed,
    LightGreen,
    LightYellow,
    LightBlue,
    LightMagenta,
    LightCyan,
    White,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl From<Color> for WireColor {
    fn from(color: Color) -> Self {
        match color {
            Color::Reset => Self::Reset,
            Color::Black => Self::Black,
            Color::Red => Self::Red,
            Color::Green => Self::Green,
            Color::Yellow => Self::Yellow,
            Color::Blue => Self::Blue,
            Color::Magenta => Self::Magenta,
            Color::Cyan => Self::Cyan,
            Color::Gray => Self::Gray,
            Color::DarkGray => Self::DarkGray,
            Color::LightRed => Self::LightRed,
            Color::LightGreen => Self::LightGreen,
            Color::LightYellow => Self::LightYellow,
            Color::LightBlue => Self::LightBlue,
            Color::LightMagenta => Self::LightMagenta,
            Color::LightCyan => Self::LightCyan,
            Color::White => Self::White,
            Color::Indexed(index) => Self::Indexed(index),
            Color::Rgb(r, g, b) => Self::Rgb(r, g, b),
        }
    }
}

impl From<WireColor> for Color {
    fn from(color: WireColor) -> Self {
        match color {
            WireColor::Reset => Self::Reset,
            WireColor::Black => Self::Black,
            WireColor::Red => Self::Red,
            WireColor::Green => Self::Green,
            WireColor::Yellow => Self::Yellow,
            WireColor::Blue => Self::Blue,
            WireColor::Magenta => Self::Magenta,
            WireColor::Cyan => Self::Cyan,
            WireColor::Gray => Self::Gray,
            WireColor::DarkGray => Self::DarkGray,
            WireColor::LightRed => Self::LightRed,
            WireColor::LightGreen => Self::LightGreen,
            WireColor::LightYellow => Self::LightYellow,
            WireColor::LightBlue => Self::LightBlue,
            WireColor::LightMagenta => Self::LightMagenta,
            WireColor::LightCyan => Self::LightCyan,
            WireColor::White => Self::White,
            WireColor::Indexed(index) => Self::Indexed(index),
            WireColor::Rgb(r, g, b) => Self::Rgb(r, g, b),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct WireCell {
    symbol: String,
    fg: WireColor,
    bg: WireColor,
    modifier: u16,
}

#[derive(Serialize, Deserialize)]
struct WireBuffer {
    width: u16,
    height: u16,
    cells: Vec<WireCell>,
}

impl WireBuffer {
    fn from_buffer(buffer: &Buffer) -> Self {
        Self {
            width: buffer.area.width,
            height: buffer.area.height,
            cells: buffer
                .content
                .iter()
                .map(|cell| WireCell {
                    symbol: cell.symbol().to_owned(),
                    fg: cell.fg.into(),
                    bg: cell.bg.into(),
                    modifier: cell.modifier.bits(),
                })
                .collect(),
        }
    }

    fn into_buffer(self) -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, self.width, self.height));
        for (dst, src) in buffer.content.iter_mut().zip(self.cells) {
            dst.set_symbol(&src.symbol);
            dst.fg = src.fg.into();
            dst.bg = src.bg.into();
            dst.modifier = Modifier::from_bits_truncate(src.modifier);
        }
        buffer
    }
}

pub(crate) fn render_fixture_buffer(
    fixture: &PaletteFixture,
    size: FixtureSize,
    no_color: bool,
) -> Buffer {
    if fixture.isolated_home && std::env::var_os(ISOLATED_HOME_MARKER_ENV).is_none() {
        return render_isolated_fixture_buffer(fixture, size, no_color);
    }
    let mut state = (fixture.build)();
    let (width, height) = size.dimensions();
    render_state_buffer(&mut state, width, height, no_color)
}

fn render_isolated_fixture_buffer(
    fixture: &PaletteFixture,
    size: FixtureSize,
    no_color: bool,
) -> Buffer {
    let worker_name = concat!(module_path!(), "::buffer_codec_and_isolated_fixture_worker")
        .split_once("::")
        .expect("test module has a crate prefix")
        .1;
    let tmp = tempfile::tempdir().expect("isolated fixture home tempdir");
    let rimz_home = tmp.path().join(".rimz");
    std::fs::create_dir_all(&rimz_home).expect("create isolated .rimz dir");
    let out_path = tmp.path().join("buffer.json");
    let exe = std::env::current_exe().expect("test executable path");
    let output = Command::new(exe)
        .args(["--exact", worker_name, "--nocapture"])
        .env("HOME", tmp.path())
        .env("RIMZ_HOME", &rimz_home)
        .env_remove("RIMZ_UNIT_TEST_RIMZ_HOME")
        .env(ISOLATED_HOME_MARKER_ENV, "1")
        .env(ISOLATED_FIXTURE_ENV, fixture.name)
        .env(ISOLATED_SIZE_ENV, size.label())
        .env(ISOLATED_NO_COLOR_ENV, if no_color { "1" } else { "0" })
        .env(ISOLATED_OUT_ENV, &out_path)
        .output()
        .expect("spawn isolated fixture worker");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "isolated fixture {}@{} failed: status={}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        fixture.name,
        size.label(),
        output.status
    );
    let bytes = std::fs::read(&out_path).expect("read isolated fixture buffer");
    let wire: WireBuffer = serde_json::from_slice(&bytes).expect("decode isolated fixture buffer");
    wire.into_buffer()
}

#[test]
fn buffer_codec_and_isolated_fixture_worker() {
    if let Ok(name) = std::env::var(ISOLATED_FIXTURE_ENV) {
        assert_isolated_test_home();
        let fixture = FIXTURES
            .iter()
            .find(|item| item.name == name)
            .unwrap_or_else(|| panic!("unknown isolated fixture {name:?}"));
        let size = FixtureSize::from_label(&std::env::var(ISOLATED_SIZE_ENV).expect("size env"));
        let no_color = std::env::var(ISOLATED_NO_COLOR_ENV).as_deref() == Ok("1");
        let out_path = PathBuf::from(std::env::var_os(ISOLATED_OUT_ENV).expect("out path env"));
        let mut state = (fixture.build)();
        let (width, height) = size.dimensions();
        let buffer = render_state_buffer(&mut state, width, height, no_color);
        let bytes = serde_json::to_vec(&WireBuffer::from_buffer(&buffer)).expect("encode buffer");
        std::fs::write(&out_path, bytes).expect("write isolated fixture buffer");
        return;
    }

    let mut original = Buffer::empty(Rect::new(0, 0, 3, 2));
    original[(0, 0)]
        .set_symbol("★")
        .set_fg(Color::Rgb(12, 34, 56))
        .set_bg(Color::Indexed(236))
        .set_style(
            ratatui::style::Style::default()
                .fg(Color::Rgb(12, 34, 56))
                .bg(Color::Indexed(236))
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        );
    original[(1, 1)].set_symbol("▶").set_fg(Color::Reset);
    let encoded = serde_json::to_vec(&WireBuffer::from_buffer(&original)).unwrap();
    let decoded: WireBuffer = serde_json::from_slice(&encoded).unwrap();
    let restored = decoded.into_buffer();
    assert_eq!(restored, original);
}

pub(crate) fn render_state_buffer(
    state: &mut PaletteState,
    width: u16,
    height: u16,
    no_color: bool,
) -> Buffer {
    let theme = PaletteTheme::resolve(&ThemeConfig::default(), true, no_color);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            render(frame, state, &theme);
        })
        .unwrap();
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
    let branch = if root_lane { "main" } else { worktree };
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
        branch: branch.to_owned(),
        pr,
        group_key,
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
            "root",
            None,
            true,
        ),
        agent_card(
            2,
            "@level-kernel",
            "claude",
            "running",
            "palette overhaul",
            "root",
            None,
            true,
        ),
        agent_card(
            3,
            "@sure-vista",
            "codex",
            "success",
            "m2 anchors",
            "root",
            None,
            true,
        ),
        agent_card(
            4,
            "@even-glyph",
            "codex",
            "success",
            "m1 anchors",
            "root",
            None,
            true,
        ),
        agent_card(
            5,
            "@early-flare",
            "claude",
            "success",
            "palette pop-up brief",
            "root",
            None,
            true,
        ),
        agent_card(
            6,
            "@simple-trace",
            "codex",
            "success",
            "palette launch feasibility",
            "root",
            None,
            true,
        ),
        agent_card(
            7,
            "@prompt-mirror",
            "claude",
            "success",
            "palette capture + latency",
            "root",
            None,
            true,
        ),
        agent_card(
            8,
            "@novel-cobalt",
            "codex",
            "success",
            "palette find/commands feasibility",
            "root",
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
            "root",
            None,
            true,
        ),
        agent_card(
            13,
            "@hardy-badge",
            "codex",
            "idle",
            "ralph usable",
            "root",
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
            worktree: "root".to_owned(),
            branch: "main".to_owned(),
            pr: None,
            group_key: "root".to_owned(),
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
            "root",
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
        worktree: "root".to_owned(),
        branch: "main".to_owned(),
        pr: None,
        group_key: "root".to_owned(),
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
        tier: None,
        effort: effort.to_owned(),
        fast: false,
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

fn places8(history: FoldedHistory) -> LaunchSetup {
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
        catalog: fixture_catalog(),
        history,
        resolved_efforts: std::collections::HashMap::new(),
        now: fixture_now(),
    }
}

fn room_places104() -> Vec<Candidate> {
    let mut cards = room16();
    cards.push(agent_card(
        17,
        "@calm-otter",
        "codex",
        "running",
        "engine dedup follow-up",
        "engine-dedup",
        None,
        false,
    ));
    cards.push(agent_card(
        18,
        "@quick-fern",
        "claude",
        "idle",
        "misc palette polish",
        "palette-misc",
        None,
        false,
    ));
    cards
}

fn places104(history: FoldedHistory) -> LaunchSetup {
    let tree = |name: &str| Tree {
        name: name.to_owned(),
        path: PathBuf::from(format!("/workspace/worktrees/{name}")),
        branch: name.to_owned(),
    };
    let mut trees = vec![
        tree("engine-dedup"),
        tree("account-facts"),
        tree("compact-strand"),
        tree("emit-flake"),
        tree("stage-file"),
        tree("palette-misc"),
    ];
    let named_others = [
        "add-comments",
        "age-clock-hour",
        "agent-transcript",
        "agy-join",
        "agy-limit-report",
        "agy-rest",
        "board-seats",
        "cache-clocks",
        "ci-test-archive",
        "ci-testkit-split",
        "claude-account-home",
        "claude-compact-read",
        "claude-plan",
        "palette-frame",
        "palette-models",
    ];
    for name in named_others {
        trees.push(tree(name));
    }
    for idx in 1..=81 {
        trees.push(tree(&format!("wt-{idx:02}")));
    }
    LaunchSetup {
        profiles: profiles39(),
        root: PathBuf::from("/workspace/main"),
        trees: Some(trees),
        catalog: fixture_catalog(),
        history,
        resolved_efforts: std::collections::HashMap::new(),
        now: fixture_now(),
    }
}

fn record_many(key: &CombinationKey, palette: usize, shell: usize, at: Timestamp) {
    for _ in 0..shell {
        launch_history::record(key, LaunchOrigin::Shell, at).expect("record shell launch");
    }
    for _ in 0..palette {
        launch_history::record(key, LaunchOrigin::Palette, at).expect("record palette launch");
    }
}

fn seed_history6() -> FoldedHistory {
    assert_isolated_test_home();
    let coder = CombinationKey::for_profile("coder").unwrap();
    launch_history::pin(&coder).expect("pin coder");
    record_many(&coder, 24, 7, hours_ago(1));

    let brain_neon = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    let brain_neon_alias = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("gemini-4-neon".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    record_many(&brain_neon, 6, 0, hours_ago(2));
    record_many(&brain_neon_alias, 0, 3, hours_ago(2));

    let brain = CombinationKey::for_profile("brainstormer").unwrap();
    record_many(&brain, 4, 2, hours_ago(24));

    let coder_slim = CombinationKey::for_profile("coder-slim").unwrap();
    record_many(&coder_slim, 3, 1, hours_ago(72));

    let documenter_fast = CombinationKey::new(CombinationFields {
        profile: "documenter".to_owned(),
        fast: Some(true),
        ..CombinationFields::default()
    })
    .unwrap();
    record_many(&documenter_fast, 2, 0, hours_ago(120));

    let debugger_xhigh = CombinationKey::new(CombinationFields {
        profile: "debugger".to_owned(),
        effort: Some("xhigh".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    record_many(&debugger_xhigh, 1, 1, hours_ago(144));

    let profiles = profiles39();
    let catalog = fixture_catalog();
    let view = launch_history::view(fixture_now(), |name| {
        profiles.iter().any(|profile| profile.name == name)
    })
    .expect("read seeded history6");
    FoldedHistory::from_view(view, &profiles, &catalog)
}

fn seed_pins_bad() -> FoldedHistory {
    assert_isolated_test_home();
    let home = rimz::disk::paths::rimz_home();
    std::fs::write(
        home.join("config.toml"),
        "[[palette.pins]]\nprofile = \"coder\"\n\n[[palette.pins]]\nprofile = \"brainstromer\"\n",
    )
    .expect("write pins-bad config");
    let coder = CombinationKey::for_profile("coder").unwrap();
    record_many(&coder, 24, 7, hours_ago(1));

    let profiles = profiles39();
    let catalog = fixture_catalog();
    let view = launch_history::view(fixture_now(), |name| {
        profiles.iter().any(|profile| profile.name == name)
    })
    .expect("read pins-bad history view");
    FoldedHistory::from_view(view, &profiles, &catalog)
}

fn seed_history_unreadable() -> FoldedHistory {
    assert_isolated_test_home();
    let coder = CombinationKey::for_profile("coder").unwrap();
    launch_history::pin(&coder).expect("pin coder before corrupting history");
    let history_dir = rimz::disk::paths::rimz_home().join("launch-history");
    std::fs::create_dir_all(&history_dir).expect("create launch-history dir");
    std::fs::write(history_dir.join("combinations.json"), "{not valid json")
        .expect("write corrupt combinations.json");

    let profiles = profiles39();
    let catalog = fixture_catalog();
    let profile_exists = |name: &str| profiles.iter().any(|profile| profile.name == name);
    assert!(
        launch_history::view(fixture_now(), profile_exists).is_err(),
        "corrupt combinations.json must fail launch_history::view"
    );
    let palette = MachineConfig::load()
        .expect("load isolated config for unreadable history")
        .palette;
    FoldedHistory::from_unreadable_history(&palette, &profiles, &catalog)
}

fn select_label(state: &mut PaletteState, label: &str) {
    let entries = state.entries();
    let idx = entries
        .iter()
        .position(|entry| entry.label == label)
        .unwrap_or_else(|| panic!("fixture label {label:?} not found"));
    state.selected = idx;
}

fn type_chars(state: &mut PaletteState, text: &str) {
    for ch in text.chars() {
        state.handle_key(KeyCode::Char(ch), KeyModifiers::NONE, 10);
    }
}

fn press_key(state: &mut PaletteState, code: KeyCode, mods: KeyModifiers) {
    state.handle_key(code, mods, 10);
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
    type_chars(&mut state, "brain");
    state.mark_launch_loading_slow();
    state
}

fn ready_new_with(history: FoldedHistory) -> PaletteState {
    let mut state =
        PaletteState::new(Mode::New, Some(pane(1)), SESSION).with_launch(places8(history));
    state.refresh(room16(), true);
    state
}

fn ready_new_with_opener(opener: Option<PaneId>) -> PaletteState {
    let mut state = PaletteState::new(Mode::New, opener, SESSION)
        .with_launch(places8(FoldedHistory::default()));
    state.refresh(room16(), true);
    state
}

fn ready_new_places104() -> PaletteState {
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), SESSION)
        .with_launch(places104(FoldedHistory::default()));
    state.refresh(room_places104(), true);
    state
}

fn build_new_recents() -> PaletteState {
    ready_new_with(seed_history6())
}

fn build_new_recents_filtered() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "neon");
    state
}

fn build_new_recent_selected_moved() -> PaletteState {
    let mut state = build_new_recents();
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_new_first_use() -> PaletteState {
    ready_new_with(FoldedHistory::default())
}

fn build_new_profiles() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    for _ in 0..3 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    state
}

fn build_new_filter_word() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain");
    state
}

fn build_new_typed() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain --model neon --effort xhigh");
    state
}

fn build_new_typed_prompt_word() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain 'fix the footer'");
    state
}

fn build_new_draft_pending() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --model");
    state
}

fn build_new_draft_flag_prefix() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain --mod");
    state
}

fn build_new_draft_flag_prefix_mid() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --mod neon");
    state
}

fn build_new_draft_invalid() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --modle neon");
    state
}

fn build_new_draft_conflict() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --model neon --tier senior");
    state
}

fn build_new_draft_refused() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain -p 'summarize the diff'");
    state
}

fn build_new_draft_two_words() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain fix the footer");
    state
}

fn build_new_model_unknown() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --model neom");
    state
}

fn build_new_picker_model() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --model neon");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    state
}

fn build_new_picker_model_nav() -> PaletteState {
    let mut state = build_new_picker_model();
    press_key(&mut state, KeyCode::Esc, KeyModifiers::NONE);
    state
}

fn build_new_picker_model_filtered() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    type_chars(&mut state, "op");
    state
}

fn build_new_picker_model_alias() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    type_chars(&mut state, "gemini-4-n");
    state
}

fn build_new_picker_model_unknown() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    type_chars(&mut state, "neom");
    state
}

fn build_new_picker_model_no_model_profile() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    state
}

fn build_new_picker_model_variant() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "conductor");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    type_chars(&mut state, "opus");
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_new_picker_effort() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --model neon");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    state
}

pub(super) fn fixture_permission_mode_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Auto => "auto",
        PermissionMode::AutoApprove => "auto-approve",
        PermissionMode::Ask => "ask",
        PermissionMode::Yolo => "yolo",
        PermissionMode::Plan => "plan",
    }
}

pub(super) fn fixture_warning_short(warning: &PreviewWarning, now: Timestamp) -> Option<String> {
    if let Some(short) = warning.short(now) {
        return Some(short);
    }
    match warning {
        PreviewWarning::Finalize(LaunchFinalizeWarning::SkippedField { agent, field, .. }) => {
            match field {
                SkippedPresetField::EffortLowered { value, level } => {
                    Some(format!("effort {value} is not on {agent}; runs at {level}"))
                }
                SkippedPresetField::Effort { value, .. }
                | SkippedPresetField::EffortNeedsModel(value)
                | SkippedPresetField::EffortNeedsModelSwitch(value) => Some(format!(
                    "effort {value} is not on {agent}; runs at its default"
                )),
                SkippedPresetField::Fast { .. }
                | SkippedPresetField::FastOff { .. }
                | SkippedPresetField::AutoCompact(_)
                | SkippedPresetField::CodeMode => None,
            }
        }
        PreviewWarning::Finalize(LaunchFinalizeWarning::TierMoved { stamp, .. }) => {
            let skip = stamp.skipped.first()?;
            let reason = match &skip.reason {
                TierSkipReason::LoggedOut => "logged out".to_owned(),
                TierSkipReason::Exhausted { until: Some(t) } => format!("out until {t}"),
                TierSkipReason::Exhausted { until: None } => "exhausted".to_owned(),
                TierSkipReason::DailyCap {
                    spend_usd, cap_usd, ..
                } => format!("daily cap ${spend_usd} of ${cap_usd}"),
            };
            Some(format!(
                "tier {} skipped {}: {reason}",
                stamp.tier, skip.model
            ))
        }
        PreviewWarning::Finalize(LaunchFinalizeWarning::PermissionModeRemapped {
            agent,
            requested,
            effective,
            ..
        }) => Some(format!(
            "{} is not on {agent}; runs in {} mode",
            fixture_permission_mode_label(*requested),
            fixture_permission_mode_label(*effective)
        )),
        PreviewWarning::Finalize(LaunchFinalizeWarning::AutoApproveRunsAsYolo {
            agent, ..
        }) => Some(format!("auto-approve is not on {agent}; runs in yolo mode")),
        PreviewWarning::AccountUnavailable {
            login,
            reason,
            checked_at,
        } => match reason {
            TierSkipReason::LoggedOut => Some(match checked_at {
                Some(ts) => format!(
                    "{login} is logged out (checked {})",
                    rimz::theme::fmt::rel_age(*ts, now)
                ),
                None => format!("{login} is logged out"),
            }),
            TierSkipReason::Exhausted { until: Some(t) } => {
                Some(format!("{login} is out until {t}"))
            }
            TierSkipReason::Exhausted { until: None } => Some(format!("{login} is exhausted")),
            TierSkipReason::DailyCap { .. } => Some(format!("{login} is at its daily cap")),
        },
        PreviewWarning::ModelMayRefuseEffort { model, effort } => {
            Some(format!("{model} may refuse effort {effort}"))
        }
        PreviewWarning::Finalize(_) => None,
    }
}

pub(super) fn minimal_resolution_preview(
    provider: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> ResolutionPreview {
    ResolutionPreview {
        provider: AgentKind::new_unchecked(provider),
        model: model.map(str::to_owned),
        model_source: None,
        tier: None,
        effort: effort.map(str::to_owned),
        effort_source: None,
        effort_asked: None,
        effort_baseline: effort.map(str::to_owned),
        account: None,
        mode: None,
        fast: None,
        place: None,
        warnings: Vec::new(),
    }
}

fn build_new_picker_effort_resolved() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --model neon");
    let req = state
        .preview_request_needed()
        .expect("switched model requests preview");
    state.apply_preview_result(PreviewResult {
        key: req.key,
        outcome: PreviewOutcome::resolved(minimal_resolution_preview(
            "antigravity",
            Some("neon"),
            Some("high"),
        )),
        resolved_at: Instant::now(),
    });
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    state
}

fn build_new_picker_effort_unchecked() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    state
}

fn build_new_picker_effort_typed() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    type_chars(&mut state, "ultra");
    state
}

fn build_new_effort_none() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --model gemini-pro-orchestrator");
    state
}

fn build_new_effort_dropped() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain --model neon --effort xhigh");
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(state.query, "+brain --model carbon");
    state
}

fn build_new_effort_unchecked_miss() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --model carbon --effort xhigh");
    state
}

fn build_new_where() -> PaletteState {
    let mut state = ready_new_places104();
    type_chars(&mut state, "brain --model neon");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    state
}

fn build_new_where_nav() -> PaletteState {
    let mut state = build_new_where();
    press_key(&mut state, KeyCode::Esc, KeyModifiers::NONE);
    state
}

fn build_new_where_new_worktree() -> PaletteState {
    let mut state = build_new_where();
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_new_where_named() -> PaletteState {
    let mut state = build_new_where();
    type_chars(&mut state, "palette-m");
    state
}

fn build_new_where_name_invalid() -> PaletteState {
    let mut state = build_new_where();
    type_chars(&mut state, "palette m");
    state
}

fn build_new_picker_open() -> PaletteState {
    let mut state = ready_new_with_opener(Some(pane(2)));
    type_chars(&mut state, "brain");
    for _ in 0..4 {
        press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    }
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_new_picker_open_no_pane() -> PaletteState {
    let mut state = ready_new_with_opener(None);
    type_chars(&mut state, "brain");
    for _ in 0..4 {
        press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    }
    state
}

fn build_new_picker_mode() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    for _ in 0..5 {
        press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    }
    for _ in 0..3 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    state
}

fn build_new_agent_name() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    type_chars(&mut state, "brainstorm-neon");
    state
}

fn build_new_agent_name_invalid() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    type_chars(&mut state, "brainstorm neon");
    state
}

fn build_new_prompt() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain -w engine-dedup");
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    type_chars(
        &mut state,
        "make the palette footer show the exact launch command, then check it against the CLI",
    );
    state
}

fn build_new_also() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --budget 5 --existing");
    state
}

fn build_new_new_pane_refused() -> PaletteState {
    let mut state =
        PaletteState::new(Mode::New, None, SESSION).with_launch(places8(FoldedHistory::default()));
    state.refresh(room16(), true);
    type_chars(&mut state, "brain --new-pane");
    state
}

fn build_new_seed_new_worktree() -> PaletteState {
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), SESSION);
    state.seed_new_worktree();
    state.set_launch_state(LaunchDataState::Ready(Box::new(places8(seed_history6()))));
    state.refresh(room16(), true);
    state
}

fn build_new_filtered() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    state
}

fn build_new_desc_match() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "cron");
    state
}

fn build_new_nav() -> PaletteState {
    let mut state = build_new_recents();
    press_key(&mut state, KeyCode::Esc, KeyModifiers::NONE);
    state
}

fn build_new_no_match() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brainstromer");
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

fn build_new_pinned() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain --model neon");
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Char('s'), KeyModifiers::CONTROL);
    state
}

fn build_new_forgot() -> PaletteState {
    let mut state = build_new_recents();
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Char('x'), KeyModifiers::CONTROL);
    state
}

fn build_new_pin_skipped() -> PaletteState {
    ready_new_with(seed_pins_bad())
}

fn build_new_history_unreadable() -> PaletteState {
    ready_new_with(seed_history_unreadable())
}

const EXIT_WIP_STDERR: &str = "\
rimz: warning: worktree `stage-file` has uncommitted changes
  2 modified files in /workspace/rimz-worktrees/stage-file
error: worktree `stage-file` has work in progress; launch fresh with `rimz agents brainstormer -w stage-file --existing`
  worktree `stage-file`: created 2h ago
  last agent activity: 15m ago
";

const EXIT_NAME_TAKEN_STDERR: &str = "\
warning: active session holds agent name `level-kernel`
  pane tmux:%2 in #root
error: agent name `level-kernel` is already in use
  pick another name with `-n <name>` or omit `-n` to generate one
";

const EXIT_UNMANAGED_STDERR: &str = "\
error: worktree `old-spike` is not RimZ-managed; rerun in a terminal to confirm entering it
";

const EXIT_ROOT_DIFFERS_STDERR: &str = "\
rimz: warning: the room root and current Git root differ
  room root: /workspace/rimz
  current git root: /workspace/other-repo
  the worktree will be created under the current Git root's configured worktree directory
  this room will not list, remove, or garbage-collect that cross-repo worktree
error: room root /workspace/rimz differs from current Git root /workspace/other-repo; pass --root /workspace/other-repo (or run from the room's checkout) for a non-interactive launch
";

fn build_new_launching() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain -w palette-m --from-trunk");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    let summary = state
        .current_launch_summary()
        .expect("launching fixture summary");
    state.begin_launch(summary);
    state.tick_launch(Duration::from_secs(4), 0);
    state
}

fn build_new_launch_failed() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain -w stage-file");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    let summary = state
        .current_launch_summary()
        .expect("launch-failed fixture summary");
    state.begin_launch(summary);
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        EXIT_WIP_STDERR.to_owned(),
    ));
    state
}

fn build_new_launch_name_taken() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain -n level-kernel");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    let summary = state
        .current_launch_summary()
        .expect("launch-name-taken fixture summary");
    state.begin_launch(summary);
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        EXIT_NAME_TAKEN_STDERR.to_owned(),
    ));
    state
}

fn build_new_launch_needs_answer() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain -w old-spike");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    let summary = state
        .current_launch_summary()
        .expect("launch-needs-answer fixture summary");
    state.begin_launch(summary);
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(i32::from(rimz::launcher::UnattendedRefusal::EXIT_CODE)),
        EXIT_UNMANAGED_STDERR.to_owned(),
    ));
    state
}

fn build_new_launch_root_differs() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    let summary = state
        .current_launch_summary()
        .expect("launch-root-differs fixture summary");
    state.begin_launch(summary);
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(i32::from(rimz::launcher::UnattendedRefusal::EXIT_CODE)),
        EXIT_ROOT_DIFFERS_STDERR.to_owned(),
    ));
    state
}

fn build_new_repeat_none() -> PaletteState {
    let mut state = build_new_recents();
    state.set_repeat_none_notice();
    state
}

fn build_new_repeat_failed() -> PaletteState {
    let recorded: Vec<String> = [
        "agents",
        "launch",
        "brainstormer",
        "--model",
        "neon",
        "-w",
        "stage-file",
        "-n",
        "lead",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let replay = prepare_repeat(&recorded, Path::new("/workspace/main"), None)
        .expect("repeat-failed replay draft");
    let mut state = build_new_recents();
    let body = replay
        .query
        .strip_prefix('+')
        .expect("repeat query starts with +");
    type_chars(&mut state, body);
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    state.begin_launch(replay.summary);
    state.finish_launch(LaunchChildOutcome::from_exit(
        Some(1),
        EXIT_WIP_STDERR.to_owned(),
    ));
    state
}

fn load_fixture_preview_config(brainstormer_mode: &str, junior_tier: &str) -> MachineConfig {
    assert_isolated_test_home();
    let rimz_home = PathBuf::from(std::env::var_os("RIMZ_HOME").expect("isolated RIMZ_HOME"));
    let agents_dir = rimz_home.join("agents");
    std::fs::create_dir_all(&agents_dir).expect("create isolated agents dir");
    std::fs::write(
        rimz_home.join("config.toml"),
        format!(
            "[tiers]\nrouting = \"fallback\"\nintern = [\"luna\", \"haiku\"]\njunior = [{junior_tier}]\nsenior = [\"opus\", \"astra\"]\nprincipal = [\"fable\"]\n"
        ),
    )
    .expect("write isolated config.toml");
    std::fs::write(
        agents_dir.join("brainstormer.md"),
        format!(
            "---\ndescription: Brainstormer fixture.\nharness: claude\nmodel: opus\neffort: high\nmode: {brainstormer_mode}\n---\nTalk through the problem.\n"
        ),
    )
    .expect("write brainstormer.md");
    std::fs::write(
        agents_dir.join("debugger.md"),
        "---\ndescription: Debugger fixture.\nharness: claude\nmodel: opus\neffort: high\nmode: auto\n---\nReproduce and diagnose.\n",
    )
    .expect("write debugger.md");
    MachineConfig::load().expect("load isolated fixture MachineConfig")
}

fn run_fixture_preview(
    state: &mut PaletteState,
    config: &MachineConfig,
    overlay: impl FnOnce(&mut ResolutionPreview),
) {
    let req = state
        .preview_request_needed()
        .expect("fixture state must produce a preview request");
    let dir = tempfile::tempdir().expect("tempdir for fixture preview");
    let ws = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(ws.clone(), dir.path()).expect("fixture runtime paths");
    let state_paths = StatePaths::under(ws, dir.path()).expect("fixture state paths");
    let effective = rimz::config::effective::load(config, dir.path()).expect("fixture effective");
    let DraftParse::Ready(draft) = LaunchDraft::parse(&req.query) else {
        panic!("fixture preview query must parse: {:?}", req.query);
    };
    let ctx = PreviewContext {
        snapshot: None,
        machine: config,
        effective: &effective,
        room: Some((&runtime, &state_paths)),
        lane: None,
        cwd: dir.path(),
        repo_root: Some(dir.path()),
    };
    let outcome = match draft.preview(&ctx) {
        Ok(mut preview) => {
            overlay(&mut preview);
            PreviewOutcome::resolved(preview)
        }
        Err(PreviewError::Refused(msg)) => PreviewOutcome::Refused(msg),
        Err(PreviewError::Failed(msg)) => PreviewOutcome::Failed(msg),
    };
    state.apply_preview_result(PreviewResult {
        key: req.key,
        outcome,
        resolved_at: Instant::now(),
    });
}

fn build_preview_fresh_mode_warning() -> PaletteState {
    let mut state =
        build_new_recents().with_warning_short_formatter(Arc::new(fixture_warning_short));
    type_chars(&mut state, "brain --model astra");
    let config = load_fixture_preview_config("auto-approve", "\"sol\", \"sonnet\"");
    run_fixture_preview(&mut state, &config, |preview| {
        preview.account = Some(PreviewAccount {
            login: "codex@rimio".parse::<LoginKey>().unwrap(),
            layer: AccountLayer::Machine,
            status: CachedAccountStatus::Ready,
            checked_at: None,
        });
        preview.mode = Some(PreviewMode {
            requested: PermissionMode::AutoApprove,
            effective: PermissionMode::Auto,
            source: Some(TuningSource::Profile("brainstormer".to_owned())),
        });
        preview.fast = Some(PreviewFast {
            state: PreviewFastState::Off,
            source: Some(TuningSource::Profile("brainstormer".to_owned())),
        });
    });
    state
}

fn build_preview_resolving() -> PaletteState {
    let mut state = build_preview_fresh_mode_warning();
    type_chars(&mut state, " --effort xhigh");
    let next_req = state
        .preview_request_needed()
        .expect("resolving fixture must need a new preview");
    let t0 = Instant::now();
    state.sync_preview_key(Some(next_req.key), t0);
    state.tick_preview_resolving(t0 + Duration::from_millis(150));
    state
}

fn build_preview_tier_moves_provider() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default())
        .with_warning_short_formatter(Arc::new(fixture_warning_short));
    type_chars(&mut state, "debug --tier junior");
    let config = load_fixture_preview_config("auto", "\"sol\"");
    run_fixture_preview(&mut state, &config, |preview| {
        preview.account = Some(PreviewAccount {
            login: "codex@rimio".parse::<LoginKey>().unwrap(),
            layer: AccountLayer::Machine,
            status: CachedAccountStatus::Ready,
            checked_at: None,
        });
        preview.mode = Some(PreviewMode {
            requested: PermissionMode::Auto,
            effective: PermissionMode::Auto,
            source: Some(TuningSource::Profile("debugger".to_owned())),
        });
        preview.fast = Some(PreviewFast {
            state: PreviewFastState::Off,
            source: Some(TuningSource::Profile("debugger".to_owned())),
        });
    });
    state
}

fn build_preview_account_logged_out() -> PaletteState {
    let mut state =
        build_new_recents().with_warning_short_formatter(Arc::new(fixture_warning_short));
    type_chars(&mut state, "brain --model astra --account default");
    let config = load_fixture_preview_config("auto-approve", "\"sol\", \"sonnet\"");
    let checked = minutes_ago(3);
    run_fixture_preview(&mut state, &config, |preview| {
        let login = "codex@default".parse::<LoginKey>().unwrap();
        preview.account = Some(PreviewAccount {
            login: login.clone(),
            layer: AccountLayer::Flag,
            status: CachedAccountStatus::Unavailable(TierSkipReason::LoggedOut),
            checked_at: Some(checked),
        });
        preview.mode = Some(PreviewMode {
            requested: PermissionMode::AutoApprove,
            effective: PermissionMode::Auto,
            source: Some(TuningSource::Profile("brainstormer".to_owned())),
        });
        preview.fast = Some(PreviewFast {
            state: PreviewFastState::Off,
            source: Some(TuningSource::Profile("brainstormer".to_owned())),
        });
        preview.warnings.push(PreviewWarning::AccountUnavailable {
            login,
            reason: TierSkipReason::LoggedOut,
            checked_at: Some(checked),
        });
    });
    state
}

fn build_preview_refused() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default())
        .with_warning_short_formatter(Arc::new(fixture_warning_short));
    type_chars(&mut state, "debug --harness claude --model astra");
    let config = load_fixture_preview_config("auto", "\"sol\", \"sonnet\"");
    run_fixture_preview(&mut state, &config, |_| {});
    state
}

fn build_preview_error() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default())
        .with_warning_short_formatter(Arc::new(fixture_warning_short));
    type_chars(&mut state, "brain");
    let req = state
        .preview_request_needed()
        .expect("preview_error fixture request");
    state.apply_preview_result(PreviewResult {
        key: req.key,
        outcome: PreviewOutcome::Failed("accounts cache unreadable".to_owned()),
        resolved_at: Instant::now(),
    });
    state
}

fn build_preview_draft_not_ready() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain --model");
    state
}

fn build_new_where_not_managed() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default())
        .with_warning_short_formatter(Arc::new(fixture_warning_short));
    type_chars(&mut state, "brain -w old-spike");
    let config = load_fixture_preview_config("auto", "\"sol\", \"sonnet\"");
    run_fixture_preview(&mut state, &config, |preview| {
        preview.model_source = Some(TuningSource::Profile("brainstormer".to_owned()));
        preview.account = Some(PreviewAccount {
            login: "claude@hooloovoo".parse::<LoginKey>().unwrap(),
            layer: AccountLayer::RoomPin,
            status: CachedAccountStatus::Ready,
            checked_at: None,
        });
        preview.mode = Some(PreviewMode {
            requested: PermissionMode::Auto,
            effective: PermissionMode::Auto,
            source: Some(TuningSource::Profile("brainstormer".to_owned())),
        });
        preview.fast = Some(PreviewFast {
            state: PreviewFastState::Off,
            source: Some(TuningSource::Profile("brainstormer".to_owned())),
        });
        preview.place = Some(WorktreeClass::Unmanaged);
    });
    state
}

fn build_enter_checking() -> PaletteState {
    let mut state = build_preview_fresh_mode_warning();
    let stale_now = Instant::now() + Duration::from_secs(31);
    let decision = state.request_launch(stale_now);
    assert!(
        matches!(decision, RevalidationDecision::Check(_)),
        "enter_checking fixture must enter checking state"
    );
    state
}

fn build_enter_new_warning() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default())
        .with_warning_short_formatter(Arc::new(fixture_warning_short));
    type_chars(&mut state, "brain");
    let config = load_fixture_preview_config("auto", "\"sol\", \"sonnet\"");
    let login = "claude@hooloovoo".parse::<LoginKey>().unwrap();
    run_fixture_preview(&mut state, &config, |preview| {
        preview.model_source = Some(TuningSource::Profile("brainstormer".to_owned()));
        preview.account = Some(PreviewAccount {
            login: login.clone(),
            layer: AccountLayer::RoomPin,
            status: CachedAccountStatus::Ready,
            checked_at: None,
        });
        preview.mode = Some(PreviewMode {
            requested: PermissionMode::Auto,
            effective: PermissionMode::Auto,
            source: Some(TuningSource::Profile("brainstormer".to_owned())),
        });
        preview.fast = Some(PreviewFast {
            state: PreviewFastState::Off,
            source: Some(TuningSource::Profile("brainstormer".to_owned())),
        });
    });
    let stale_now = Instant::now() + Duration::from_secs(31);
    let RevalidationDecision::Check(req) = state.request_launch(stale_now) else {
        panic!("enter_new_warning fixture must trigger revalidation check");
    };
    let dir = tempfile::tempdir().expect("tempdir for revalidation preview");
    let ws = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(ws.clone(), dir.path()).expect("fixture runtime paths");
    let state_paths = StatePaths::under(ws, dir.path()).expect("fixture state paths");
    let effective = rimz::config::effective::load(&config, dir.path()).expect("fixture effective");
    let DraftParse::Ready(draft) = LaunchDraft::parse(&req.query) else {
        panic!("revalidation query must parse");
    };
    let ctx = PreviewContext {
        snapshot: None,
        machine: &config,
        effective: &effective,
        room: Some((&runtime, &state_paths)),
        lane: None,
        cwd: dir.path(),
        repo_root: Some(dir.path()),
    };
    let mut preview = draft.preview(&ctx).expect("revalidation preview");
    preview.model_source = Some(TuningSource::Profile("brainstormer".to_owned()));
    preview.account = Some(PreviewAccount {
        login: login.clone(),
        layer: AccountLayer::RoomPin,
        status: CachedAccountStatus::Unavailable(TierSkipReason::LoggedOut),
        checked_at: None,
    });
    preview.mode = Some(PreviewMode {
        requested: PermissionMode::Auto,
        effective: PermissionMode::Auto,
        source: Some(TuningSource::Profile("brainstormer".to_owned())),
    });
    preview.fast = Some(PreviewFast {
        state: PreviewFastState::Off,
        source: Some(TuningSource::Profile("brainstormer".to_owned())),
    });
    preview.warnings.push(PreviewWarning::AccountUnavailable {
        login,
        reason: TierSkipReason::LoggedOut,
        checked_at: None,
    });
    let outcome = state.apply_preview_result_checked(PreviewResult {
        key: req.key,
        outcome: PreviewOutcome::resolved(preview),
        resolved_at: stale_now + Duration::from_millis(40),
    });
    assert_eq!(outcome, PreviewApplyOutcome::Updated);
    state
}

fn build_plan_view_loading() -> PaletteState {
    let mut state = build_preview_fresh_mode_warning();
    let t0 = Instant::now();
    let _ = state
        .open_plan_view(t0)
        .expect("plan_view_loading must open plan view");
    state
}

fn build_plan_view() -> PaletteState {
    let mut state = build_plan_view_loading();
    let plan: ExplainPlan = serde_json::from_str(include_str!("fixtures/plan_view_explain.json"))
        .expect("plan_view fixture explain JSON must deserialize");
    state.set_plan_loaded_for_test(plan, Instant::now());
    state
}

fn build_plan_view_error() -> PaletteState {
    let mut state = build_plan_view_loading();
    state.set_plan_error_for_test("cannot read accounts cache: permission denied".to_owned());
    state
}
