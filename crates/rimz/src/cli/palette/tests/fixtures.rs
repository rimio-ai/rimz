use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use rimz::address::{AddressContext, ChannelOrigin, closed};
use rimz::agents::account::{AccountProbeError, AccountsCache, ProviderRecord, RecordedLogin};
use rimz::agents::{
    AgentState, AgentStatus, AskKind, DelegatedWait, DelegatedWaitStart, ModelCatalog, OpenAsk,
};
use rimz::command_history::CommandUse;
use rimz::config::keys::RoomKeymap;
use rimz::config::keys::sidebar::SidebarKeymap;
use rimz::config::quick::{CurrentValue, IgnoredFile, QUICK_SETTINGS};
use rimz::config::{CombinationFields, CombinationKey, MachineConfig, ThemeConfig};
use rimz::ids::{AgentKind, AskId, Lane, LoginKey, PaneId, WorkspaceId};
use rimz::launch_history::{self, LaunchOrigin};
use rimz::launcher::answer_channel::{
    ChannelInteraction, ChildMessage, LaunchAsk, LaunchRefusal, RecvStatus,
};
use rimz::launcher::{Interaction, Notice as LauncherNotice};
use rimz::mux::room_settings::{AppliedKeymap, RoomKeysRecord};
use rimz::store::snapshot::{
    AgentCard, ProcessCard, ProcessState, RowCard, SidebarInactive, SidebarPlace, SidebarRow,
    SidebarSnapshot, SidebarSubAgent, SidebarWorktreeGroup, SidebarWorktreeKind, WorktreeCi,
    WorktreePrState, WorktreeTrunkSync,
};
use rimz::workspace::{ResolvedWorkspace, RootClass};
use rimz::worktree::{LandedVerdict, WorktreeStateWord};
use rimz::{RuntimePaths, StatePaths};
use serde::{Deserialize, Serialize};

use crate::cli::agents_cmd::draft::{
    DraftParse, LaunchDraft, PreviewContext, PreviewError, ResolutionPreview, TeamDraft,
    TeamDraftParse,
};
use crate::cli::complete::Candidate as CompleteCandidate;
use crate::cli::palette::actions::{CardPlace, load_team_seats};
use crate::cli::palette::command_form::{
    CommandFormFieldId, CommandPickerKind, CompleterLoadState,
};
use crate::cli::palette::commands::CommandCatalogCache;
use crate::cli::palette::keys::KeysData;
use crate::cli::palette::launch::{
    ContinueFocusTarget, ContinueReason, ContinueReport, ContinueRunKind, ContinueSeatOutcome,
    ContinueStopKind, FoldedHistory, LaunchDataState, LaunchSetup, Profile, SeatOutcomeKind, Team,
    Tree, classify_continue_reason, load_teams,
};
use crate::cli::palette::model::{
    AskChoice, Candidate, CatalogLoadApply, ClosedRow, ClosedState, KeyOutcome, LaunchChildOutcome,
    PaletteDraft, PaletteState, PreviewApplyOutcome, RevalidationDecision, RoomRoster, RowAgeClock,
    candidates, rest_inbox_key, room_roster_with_root_at, status_head_from_str,
};
use crate::cli::palette::mouse::{FormRowTarget, HitTarget, RowHitId};
use crate::cli::palette::new_draft::{PreviewOutcome, PreviewResult};
use crate::cli::palette::output::{ActOutcome, OutputStatus, format_act_failure_notice};
use crate::cli::palette::picker::FormField;
use crate::cli::palette::plan::ExplainPlan;
use crate::cli::palette::settings::PendingSettingWrite;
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
    run_isolated_test_case_with_env(test_name, case_env, case, &[]);
}

pub(crate) fn run_isolated_test_case_with_env(
    test_name: &str,
    case_env: &str,
    case: &str,
    extra_env: &[(&str, Option<&str>)],
) {
    let tmp = tempfile::tempdir().expect("isolated home tempdir");
    let rimz_home = tmp.path().join(".rimz");
    std::fs::create_dir_all(&rimz_home).expect("create isolated .rimz dir");
    let exe = std::env::current_exe().expect("test executable path");
    let mut cmd = Command::new(exe);
    cmd.args(["--exact", test_name, "--nocapture"])
        .env("HOME", tmp.path())
        .env("RIMZ_HOME", &rimz_home)
        .env_remove("RIMZ_UNIT_TEST_RIMZ_HOME")
        .env(ISOLATED_HOME_MARKER_ENV, "1")
        .env(case_env, case);
    for (key, value) in extra_env {
        match value {
            Some(value) => {
                cmd.env(key, value);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    let output = cmd.output().expect("spawn isolated test case");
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
    Popup,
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
            Self::Popup => (98, 22),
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
            Self::Popup => "98x22",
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
            "98x22" => Self::Popup,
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
        name: "agents.scrolled",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_scrolled,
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
        name: "agents.inbox",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::B80],
        isolated_home: false,
        build: build_agents_inbox,
    },
    PaletteFixture {
        name: "agents.inbox-permission",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_inbox_permission,
    },
    PaletteFixture {
        name: "agents.inbox-none",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_inbox_none,
    },
    PaletteFixture {
        name: "agents.inbox-opener-waits",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_inbox_opener_waits,
    },
    PaletteFixture {
        name: "agents.inbox-child-asks",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_agents_inbox_child_asks,
    },
    PaletteFixture {
        name: "agents.landed-fresh-lane",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_agents_landed_fresh_lane,
    },
    PaletteFixture {
        name: "agents.closed-seat",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_closed_seat,
    },
    PaletteFixture {
        name: "agents.closed-solo",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_closed_solo,
    },
    PaletteFixture {
        name: "agents.closed-child",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_closed_child,
    },
    PaletteFixture {
        name: "agents.closed-capped",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_closed_capped,
    },
    PaletteFixture {
        name: "agents.closed-reopening",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_closed_reopening,
    },
    PaletteFixture {
        name: "agents.closed-refused",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_closed_refused,
    },
    PaletteFixture {
        name: "agents.closed-worktree-gone",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_closed_worktree_gone,
    },
    PaletteFixture {
        name: "agents.closed-worktree-gone-notice",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_closed_worktree_gone_notice,
    },
    PaletteFixture {
        name: "agents.closed-no-session",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_closed_no_session,
    },
    PaletteFixture {
        name: "agents.closed-loading",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_closed_loading,
    },
    PaletteFixture {
        name: "agents.closed-error",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_closed_error,
    },
    PaletteFixture {
        name: "agents.no-cards-closed",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_no_cards_closed,
    },
    PaletteFixture {
        name: "agents.filter-team",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_agents_filter_team,
    },
    PaletteFixture {
        name: "agents.filter-closed-only",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_filter_closed_only,
    },
    PaletteFixture {
        name: "agents.no-match-loading",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_no_match_loading,
    },
    PaletteFixture {
        name: "agents.scope-all",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_scope_all,
    },
    PaletteFixture {
        name: "agents.scope-filtered",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_scope_filtered,
    },
    PaletteFixture {
        name: "agents.rowless",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_agents_rowless,
    },
    PaletteFixture {
        name: "agents.hibernating",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_hibernating,
    },
    PaletteFixture {
        name: "agents.paused-unread",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_paused_unread,
    },
    PaletteFixture {
        name: "agents.sleeping",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_sleeping,
    },
    PaletteFixture {
        name: "agents.process-stuck",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_process_stuck,
    },
    PaletteFixture {
        name: "agents.headers-dropped",
        sizes: &[FixtureSize::M],
        isolated_home: false,
        build: build_agents_headers_dropped,
    },
    PaletteFixture {
        name: "agents.inbox-shared-role",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_agents_inbox_shared_role,
    },
    PaletteFixture {
        name: "agents.prefix-pending",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_prefix_pending,
    },
    PaletteFixture {
        name: "agents.prefix-pending-tmux",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_agents_prefix_pending_tmux,
    },
    PaletteFixture {
        name: "agents.prefix-unbound",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_prefix_unbound,
    },
    PaletteFixture {
        name: "agents.search-address",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_search_address,
    },
    PaletteFixture {
        name: "agents.search-tokens",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_search_tokens,
    },
    PaletteFixture {
        name: "agents.closed-shared-role",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_agents_closed_shared_role,
    },
    PaletteFixture {
        name: "commands.target",
        sizes: &[FixtureSize::L, FixtureSize::S, FixtureSize::M],
        isolated_home: false,
        build: build_commands_target,
    },
    PaletteFixture {
        name: "commands.no-target",
        sizes: &[FixtureSize::L, FixtureSize::S],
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
        name: "commands.catalog",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_commands_catalog,
    },
    PaletteFixture {
        name: "commands.fresh",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_fresh,
    },
    PaletteFixture {
        name: "commands.fit-failed",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_commands_fit_failed,
    },
    PaletteFixture {
        name: "commands.short-query",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_commands_short_query,
    },
    PaletteFixture {
        name: "commands.danger-threshold",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_danger_threshold,
    },
    PaletteFixture {
        name: "commands.help-match",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_help_match,
    },
    PaletteFixture {
        name: "commands.no-match",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_no_match,
    },
    PaletteFixture {
        name: "commands.argv-ok",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_argv_ok,
    },
    PaletteFixture {
        name: "commands.argv-pending",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_argv_pending,
    },
    PaletteFixture {
        name: "commands.argv-error",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_argv_error,
    },
    PaletteFixture {
        name: "commands.form",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_commands_form,
    },
    PaletteFixture {
        name: "commands.picker-enum",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_commands_picker_enum,
    },
    PaletteFixture {
        name: "commands.picker-flags",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_picker_flags,
    },
    PaletteFixture {
        name: "commands.picker-worktree",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_picker_worktree,
    },
    PaletteFixture {
        name: "commands.worktree-picker-landed",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_commands_worktree_picker_landed,
    },
    PaletteFixture {
        name: "commands.worktree-picker-loading",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_commands_worktree_picker_loading,
    },
    PaletteFixture {
        name: "commands.picker-loading",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_picker_loading,
    },
    PaletteFixture {
        name: "commands.picker-failed",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_picker_failed,
    },
    PaletteFixture {
        name: "commands.picker-more",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_picker_more,
    },
    PaletteFixture {
        name: "commands.required",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_required,
    },
    PaletteFixture {
        name: "commands.history-error",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_history_error,
    },
    PaletteFixture {
        name: "commands.forgot",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_forgot,
    },
    PaletteFixture {
        name: "commands.act-running",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_act_running,
    },
    PaletteFixture {
        name: "commands.prefix-switch",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_commands_prefix_switch,
    },
    PaletteFixture {
        name: "commands.for-shared-role",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_commands_for_shared_role,
    },
    PaletteFixture {
        name: "commands.for-closed",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_commands_for_closed,
    },
    PaletteFixture {
        name: "output.done",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_output_done,
    },
    PaletteFixture {
        name: "output.nowrap",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_output_nowrap,
    },
    PaletteFixture {
        name: "output.find",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_output_find,
    },
    PaletteFixture {
        name: "output.truncated",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_output_truncated,
    },
    PaletteFixture {
        name: "output.running",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_output_running,
    },
    PaletteFixture {
        name: "output.scrolled",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_output_scrolled,
    },
    PaletteFixture {
        name: "output.failed",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_output_failed,
    },
    PaletteFixture {
        name: "commands.output-canceled",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_output_canceled,
    },
    PaletteFixture {
        name: "output.start-failed",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_output_start_failed,
    },
    PaletteFixture {
        name: "output.empty",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_output_empty,
    },
    PaletteFixture {
        name: "output.find-none",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_output_find_none,
    },
    PaletteFixture {
        name: "settings.theme-picker",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_settings_theme_picker,
    },
    PaletteFixture {
        name: "settings.saved-live",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_settings_saved_live,
    },
    PaletteFixture {
        name: "settings.saved-width",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_settings_saved_width,
    },
    PaletteFixture {
        name: "settings.saved-reload",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_settings_saved_reload,
    },
    PaletteFixture {
        name: "settings.keymap-native",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_settings_keymap_native,
    },
    PaletteFixture {
        name: "settings.refused",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_settings_refused,
    },
    PaletteFixture {
        name: "settings.not-in-effect",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_settings_not_in_effect,
    },
    PaletteFixture {
        name: "keys.list",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_keys_list,
    },
    PaletteFixture {
        name: "keys.search",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_keys_search,
    },
    PaletteFixture {
        name: "keys.no-match",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_keys_no_match,
    },
    PaletteFixture {
        name: "keys.native-style",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_keys_native_style,
    },
    PaletteFixture {
        name: "keys.ignored-binding",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_keys_ignored_binding,
    },
    PaletteFixture {
        name: "keys.pending-reload",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_keys_pending_reload,
    },
    PaletteFixture {
        name: "keys.pending-reopened",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_keys_pending_reopened,
    },
    PaletteFixture {
        name: "keys.pending-just-sent",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_keys_pending_just_sent,
    },
    PaletteFixture {
        name: "keys.pending-not-taken",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_keys_pending_not_taken,
    },
    PaletteFixture {
        name: "commands.pending-reopened",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_commands_pending_reopened,
    },
    PaletteFixture {
        name: "commands.keys-row-pending",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_commands_keys_row_pending,
    },
    PaletteFixture {
        name: "commands.pending-typed-form",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_pending_typed_form,
    },
    PaletteFixture {
        name: "commands.pending-target-row",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_commands_pending_target_row,
    },
    PaletteFixture {
        name: "keys.pending-reverted",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_keys_pending_reverted,
    },
    PaletteFixture {
        name: "keys.no-record",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_keys_no_record,
    },
    PaletteFixture {
        name: "keys.custom",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_keys_custom,
    },
    PaletteFixture {
        name: "keys.custom-excluded",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_keys_custom_excluded,
    },
    PaletteFixture {
        name: "keys.native-tool",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_keys_native_tool,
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
        name: "new.open-picker-pane",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_open_picker_pane,
    },
    PaletteFixture {
        name: "new.open-picker-shell",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_open_picker_shell,
    },
    PaletteFixture {
        name: "new.picked-before-profile",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_picked_before_profile,
    },
    PaletteFixture {
        name: "new.draft-kept",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_new_draft_kept,
    },
    PaletteFixture {
        name: "new.open-picker-no-opener",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_open_picker_no_opener,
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
        name: "new.pinned-row-draft-differs",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_new_pinned_row_draft_differs,
    },
    PaletteFixture {
        name: "new.draft-pinned",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_new_draft_pinned,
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
        name: "new.launching-esc",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_new_launching_esc,
    },
    PaletteFixture {
        name: "new.launch-failed",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_new_launch_failed,
    },
    PaletteFixture {
        name: "new.launch-failed-split",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_new_launch_failed_split,
    },
    PaletteFixture {
        name: "new.launch-name-taken",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_new_launch_name_taken,
    },
    PaletteFixture {
        name: "ask_unmanaged",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_ask_unmanaged,
    },
    PaletteFixture {
        name: "ask_cross_repo",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_ask_cross_repo,
    },
    PaletteFixture {
        name: "refused_work_in_progress",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_refused_work_in_progress,
    },
    PaletteFixture {
        name: "refused_work_in_progress_retry_selected",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_refused_work_in_progress_retry_selected,
    },
    PaletteFixture {
        name: "refused_work_in_progress_resume",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_refused_work_in_progress_resume,
    },
    PaletteFixture {
        name: "refused_work_in_progress_resume_retry_selected",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_refused_work_in_progress_resume_retry_selected,
    },
    PaletteFixture {
        name: "answered_no",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_answered_no,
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
        isolated_home: true,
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
        name: "new.where-not-managed-from-trunk",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_new_where_not_managed_from_trunk,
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
        name: "plan_view_team",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_plan_view_team,
    },
    PaletteFixture {
        name: "plan_view_team_partly_live",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_plan_view_team_partly_live,
    },
    PaletteFixture {
        name: "team_row",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_team_row,
    },
    PaletteFixture {
        name: "team_form",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_team_form,
    },
    PaletteFixture {
        name: "team_form_partly_live",
        sizes: &[FixtureSize::L, FixtureSize::Popup, FixtureSize::S],
        isolated_home: true,
        build: build_team_form_partly_live,
    },
    PaletteFixture {
        name: "team_form_partly_live_prompt",
        sizes: &[FixtureSize::L, FixtureSize::Popup],
        isolated_home: true,
        build: build_team_form_partly_live_prompt,
    },
    PaletteFixture {
        name: "team_form_mixed_partly_live",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_team_form_mixed_partly_live,
    },
    PaletteFixture {
        name: "team_where_picker",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_team_where_picker,
    },
    PaletteFixture {
        name: "team_peer_where_not_managed",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_team_peer_where_not_managed,
    },
    PaletteFixture {
        name: "team_per_agent_flag",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_team_per_agent_flag,
    },
    PaletteFixture {
        name: "editor_empty",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_editor_empty,
    },
    PaletteFixture {
        name: "editor_three_paragraphs",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_editor_three_paragraphs,
    },
    PaletteFixture {
        name: "editor_history_list",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_editor_history_list,
    },
    PaletteFixture {
        name: "editor_paste_into_query",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_editor_paste_into_query,
    },
    PaletteFixture {
        name: "editor_back_from_external",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_editor_back_from_external,
    },
    PaletteFixture {
        name: "editor_external_failed",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_editor_external_failed,
    },
    PaletteFixture {
        name: "editor_over_cap",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_editor_over_cap,
    },
    PaletteFixture {
        name: "actions_new_here",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_actions_new_here,
    },
    PaletteFixture {
        name: "actions_continue",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_actions_continue,
    },
    PaletteFixture {
        name: "actions_continue_fresh",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_actions_continue_fresh,
    },
    PaletteFixture {
        name: "actions_all_live_muted",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_actions_all_live_muted,
    },
    PaletteFixture {
        name: "actions_lane_not_worktree",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_actions_lane_not_worktree,
    },
    PaletteFixture {
        name: "actions.show",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_actions_show,
    },
    PaletteFixture {
        name: "actions.restart",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_actions_restart,
    },
    PaletteFixture {
        name: "actions.stop",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_actions_stop,
    },
    PaletteFixture {
        name: "actions.stop-not-resumable",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_actions_stop_not_resumable,
    },
    PaletteFixture {
        name: "actions.closed-seat",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: true,
        build: build_actions_closed_seat,
    },
    PaletteFixture {
        name: "actions.process",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_actions_process,
    },
    PaletteFixture {
        name: "actions.rowless",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_actions_rowless,
    },
    PaletteFixture {
        name: "new_seeded_from_card",
        sizes: &[FixtureSize::S],
        isolated_home: true,
        build: build_new_seeded_from_card,
    },
    PaletteFixture {
        name: "too-small",
        sizes: &[FixtureSize::TooSmall],
        isolated_home: false,
        build: build_agents_populated,
    },
    PaletteFixture {
        name: "mouse.click-select",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_mouse_click_select,
    },
    PaletteFixture {
        name: "mouse.click-header",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_click_header,
    },
    PaletteFixture {
        name: "mouse.wheel-down",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_mouse_wheel_down,
    },
    PaletteFixture {
        name: "mouse.wheel-details",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_wheel_details,
    },
    PaletteFixture {
        name: "mouse.tab-commands",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_mouse_tab_commands,
    },
    PaletteFixture {
        name: "mouse.tab-return-new",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_tab_return_new,
    },
    PaletteFixture {
        name: "mouse.picker-click-preview",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_mouse_picker_click_preview,
    },
    PaletteFixture {
        name: "mouse.breadcrumb-back",
        sizes: &[FixtureSize::L, FixtureSize::S],
        isolated_home: false,
        build: build_mouse_breadcrumb_back,
    },
    PaletteFixture {
        name: "mouse.right-click-actions",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_right_click_actions,
    },
    PaletteFixture {
        name: "mouse.flags-toggle",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_mouse_flags_toggle,
    },
    PaletteFixture {
        name: "mouse.output-running-click",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_output_running_click,
    },
    PaletteFixture {
        name: "mouse.act-running",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_mouse_act_running,
    },
    PaletteFixture {
        name: "mouse.asks-guard",
        sizes: &[FixtureSize::L],
        isolated_home: true,
        build: build_mouse_asks_guard,
    },
    PaletteFixture {
        name: "mouse.stale-refresh",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_stale_refresh,
    },
    PaletteFixture {
        name: "mouse.keys-row",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_keys_row,
    },
    PaletteFixture {
        name: "mouse.too-small",
        sizes: &[FixtureSize::TooSmall],
        isolated_home: false,
        build: build_mouse_too_small,
    },
    PaletteFixture {
        name: "mouse.keys-excluded-custom",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_keys_excluded_custom,
    },
    PaletteFixture {
        name: "mouse.catalog-late",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_catalog_late,
    },
    PaletteFixture {
        name: "mouse.form-click-model",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_form_click_model,
    },
    PaletteFixture {
        name: "mouse.strip-tab",
        sizes: &[FixtureSize::S],
        isolated_home: false,
        build: build_mouse_strip_tab,
    },
    PaletteFixture {
        name: "mouse.output-wheel",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_output_wheel,
    },
    PaletteFixture {
        name: "mouse.prompt-cursor",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_prompt_cursor,
    },
    PaletteFixture {
        name: "mouse.commands-arg-click",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_commands_arg_click,
    },
    PaletteFixture {
        name: "mouse.settings-wheel-preview",
        sizes: &[FixtureSize::L],
        isolated_home: false,
        build: build_mouse_settings_wheel_preview,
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
        .current_dir(tmp.path())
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
    render_state_buffer_at(state, width, height, no_color, None, false)
}

pub(crate) fn render_state_buffer_at(
    state: &mut PaletteState,
    width: u16,
    height: u16,
    no_color: bool,
    now: Option<Instant>,
    user_input: bool,
) -> Buffer {
    let mut config = ThemeConfig::default();
    if let Some(scheme) = state.preview_theme_scheme() {
        config.scheme = Some(scheme);
    }
    let theme = PaletteTheme::resolve(&config, true, no_color);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut outcome = crate::cli::palette::ui::RenderOutcome::default();
    terminal
        .draw(|frame| {
            outcome = render(frame, state, &theme);
        })
        .unwrap();
    state.commit_frame_hits(outcome.hits, now, user_input);
    terminal.backend().buffer().clone()
}

pub(crate) fn find_text_cell_on_row(buf: &Buffer, y: u16, needle: &str) -> Option<(u16, u16)> {
    let mut x_for_byte: Vec<(usize, u16)> = Vec::new();
    let mut line = String::new();
    for x in 0..buf.area.width {
        let sym = buf[(x, y)].symbol();
        if !sym.is_empty() {
            x_for_byte.push((line.len(), x));
            line.push_str(sym);
        }
    }
    let byte_idx = line.find(needle)?;
    let &(_, col) = x_for_byte.iter().find(|&&(b, _)| b == byte_idx)?;
    Some((col, y))
}

pub(crate) fn find_text_cell(buf: &Buffer, needle: &str) -> Option<(u16, u16)> {
    (0..buf.area.height).find_map(|y| find_text_cell_on_row(buf, y, needle))
}

pub(crate) fn mouse_event(
    kind: MouseEventKind,
    column: u16,
    row: u16,
    modifiers: KeyModifiers,
) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    })
}

pub(crate) fn click_at(
    state: &mut PaletteState,
    x: u16,
    y: u16,
    now: Instant,
) -> Option<KeyOutcome> {
    state.handle_event(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            x,
            y,
            KeyModifiers::NONE,
        ),
        10,
        Some(now),
    )
}

pub(crate) fn right_click_at(
    state: &mut PaletteState,
    x: u16,
    y: u16,
    now: Instant,
) -> Option<KeyOutcome> {
    state.handle_event(
        mouse_event(
            MouseEventKind::Down(MouseButton::Right),
            x,
            y,
            KeyModifiers::NONE,
        ),
        10,
        Some(now),
    )
}

pub(crate) fn wheel_at(
    state: &mut PaletteState,
    x: u16,
    y: u16,
    down: bool,
    now: Instant,
) -> Option<KeyOutcome> {
    let kind = if down {
        MouseEventKind::ScrollDown
    } else {
        MouseEventKind::ScrollUp
    };
    state.handle_event(mouse_event(kind, x, y, KeyModifiers::NONE), 10, Some(now))
}

pub(crate) fn click_text(
    state: &mut PaletteState,
    width: u16,
    height: u16,
    needle: &str,
    now: Instant,
) -> Option<KeyOutcome> {
    let buf = render_state_buffer_at(state, width, height, true, Some(now), false);
    let (x, y) = find_text_cell(&buf, needle).unwrap_or_else(|| {
        panic!("click_text could not find {needle:?} in {width}x{height} frame")
    });
    let outcome = click_at(state, x, y, now);
    if outcome.is_some() {
        let _ = render_state_buffer_at(state, width, height, true, Some(now), true);
    }
    outcome
}

pub(crate) fn double_click_text(
    state: &mut PaletteState,
    width: u16,
    height: u16,
    needle: &str,
    now: Instant,
) -> Option<KeyOutcome> {
    let buf = render_state_buffer_at(state, width, height, true, Some(now), false);
    let (x, y) = find_text_cell(&buf, needle).unwrap_or_else(|| {
        panic!("double_click_text could not find {needle:?} in {width}x{height} frame")
    });
    let first = click_at(state, x, y, now);
    if first.is_some() {
        let _ = render_state_buffer_at(state, width, height, true, Some(now), true);
    }
    let second_at = now + Duration::from_millis(120);
    let outcome = click_at(state, x, y, second_at);
    if outcome.is_some() {
        let _ = render_state_buffer_at(state, width, height, true, Some(second_at), true);
    }
    outcome
}

pub(crate) fn right_click_text(
    state: &mut PaletteState,
    width: u16,
    height: u16,
    needle: &str,
    now: Instant,
) -> Option<KeyOutcome> {
    let buf = render_state_buffer_at(state, width, height, true, Some(now), false);
    let (x, y) = find_text_cell(&buf, needle).unwrap_or_else(|| {
        panic!("right_click_text could not find {needle:?} in {width}x{height} frame")
    });
    let outcome = right_click_at(state, x, y, now);
    if outcome.is_some() {
        let _ = render_state_buffer_at(state, width, height, true, Some(now), true);
    }
    outcome
}

pub(crate) fn refresh_with(
    state: &mut PaletteState,
    roster: RoomRoster,
    width: u16,
    height: u16,
    now: Instant,
) -> Buffer {
    state.refresh_room_at(roster, true, inbox_fixture_now());
    render_state_buffer_at(state, width, height, true, Some(now), false)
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
    let place = if root_lane {
        CardPlace::RoomCheckout {
            name: "main".to_owned(),
            path: checkout.clone(),
        }
    } else {
        CardPlace::Worktree {
            name: worktree.to_owned(),
            path: checkout.clone(),
        }
    };
    Candidate {
        id: format!("card-{num}"),
        pane: Some(pane(num)),
        target: format!("{handle}#{worktree}"),
        focus_target: None,
        agent: true,
        compact: true,
        label: handle.to_owned(),
        name: String::new(),
        role: None,
        kind: kind.to_owned(),
        status: status.to_owned(),
        description: desc.to_owned(),
        row_description: desc.to_owned(),
        lane: Some(if root_lane { "root" } else { worktree }.to_owned()),
        worktree: worktree.to_owned(),
        branch: branch.to_owned(),
        pr,
        group_key,
        checkout: Some(checkout),
        place,
        cohort: None,
        team: None,
        status_head: status_head_from_str(true, status),
        age_clock: RowAgeClock::None,
        unread: false,
        inbox_key: rest_inbox_key(num as usize),
        ask_kind: None,
        ask_detail: None,
        extra_asks: 0,
        error_or_pause_reason: None,
        hibernating: false,
        model_display: None,
        effort: None,
        fast: false,
        last_activity: None,
        registered_at: None,
        context_percent: None,
        resumable: true,
        plan_ask_id: None,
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
            focus_target: None,
            agent: false,
            compact: false,
            label: "sh".to_owned(),
            name: String::new(),
            role: None,
            kind: String::new(),
            status: "idle".to_owned(),
            description: String::new(),
            row_description: String::new(),
            lane: None,
            worktree: "root".to_owned(),
            branch: "main".to_owned(),
            pr: None,
            group_key: "root".to_owned(),
            checkout: Some(PathBuf::from("/workspace/main")),
            place: CardPlace::RoomCheckout {
                name: "main".to_owned(),
                path: PathBuf::from("/workspace/main"),
            },
            cohort: None,
            team: None,
            status_head: status_head_from_str(false, "idle"),
            age_clock: RowAgeClock::None,
            unread: false,
            inbox_key: rest_inbox_key(16),
            ask_kind: None,
            ask_detail: None,
            extra_asks: 0,
            error_or_pause_reason: None,
            hibernating: false,
            model_display: None,
            effort: None,
            fast: false,
            last_activity: None,
            registered_at: None,
            context_percent: None,
            resumable: false,
            plan_ask_id: None,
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
        teams: Vec::new(),
        teams_load_notice: None,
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
        prompt_history_enabled: true,
        prompt_history: Vec::new(),
        prompt_history_notice: None,
        editor_name: "nvim".to_owned(),
        now: Some(fixture_now()),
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
        teams: Vec::new(),
        teams_load_notice: None,
        root: PathBuf::from("/workspace/main"),
        trees: Some(trees),
        catalog: fixture_catalog(),
        history,
        resolved_efforts: std::collections::HashMap::new(),
        prompt_history_enabled: true,
        prompt_history: Vec::new(),
        prompt_history_notice: None,
        editor_name: "nvim".to_owned(),
        now: Some(fixture_now()),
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

fn build_agents_scrolled() -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh(room31(), true);
    select_label(&mut state, "@fair-pine");
    state.scroll = 4;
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

fn inbox_fixture_now() -> Timestamp {
    "2026-12-09T14:00:00Z"
        .parse()
        .expect("static inbox fixture timestamp")
}

fn inbox_mins_ago(now: Timestamp, mins: i64) -> Timestamp {
    now.checked_sub(SignedDuration::from_mins(mins))
        .expect("inbox fixture minutes arithmetic")
}

fn inbox_hours_ago(now: Timestamp, hours: i64) -> Timestamp {
    now.checked_sub(SignedDuration::from_hours(hours))
        .expect("inbox fixture hours arithmetic")
}

#[expect(
    clippy::too_many_arguments,
    reason = "builds paired SidebarRow and AgentState for inbox snapshot fixtures"
)]
fn inbox_fixture_agent(
    id: &str,
    pane_num: u32,
    kind: &str,
    handle: &str,
    status: AgentStatus,
    unread: bool,
    last_activity: Timestamp,
    mut card: AgentCard,
) -> (SidebarRow, AgentState) {
    card.status = status;
    let pane_ref: rimz::pane::PaneRef = serde_json::from_value(serde_json::json!({
        "pane_id": pane(pane_num),
        "session_name": SESSION,
    }))
    .expect("fixture pane ref");
    let registered_at = card.registered_at;
    let row = SidebarRow {
        id: id.to_owned(),
        name: kind.to_owned(),
        pane: Some(pane_ref.clone()),
        worktree_path: None,
        checkout: None,
        worktree_branch: None,
        channel: None,
        lane: None,
        unread,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity,
        card: RowCard::Agent(card.into()),
    };
    let mut agent = AgentState::stub(kind, id, status);
    agent.pane = Some(pane_ref);
    agent.name = Some(handle.to_owned());
    agent.name_explicit = true;
    agent.last_activity = last_activity;
    agent.last_seen = last_activity;
    agent.registered_at = registered_at;
    agent.waiting_since = (status == AgentStatus::Waiting).then_some(last_activity);
    (row, agent)
}

fn inbox_fixture_group(
    key: &str,
    label: &str,
    branch: Option<&str>,
    kind: SidebarWorktreeKind,
    root_lane: bool,
    rows: Vec<SidebarRow>,
) -> SidebarWorktreeGroup {
    SidebarWorktreeGroup {
        key: key.to_owned(),
        label: label.to_owned(),
        label_qualifier: None,
        branch: branch.map(str::to_owned),
        kind,
        place: None,
        team: None,
        cohort_effort: None,
        pipeline: None,
        workflows: Vec::new(),
        stalled_since: None,
        status_counts: Vec::new(),
        rows: rows.into(),
        diff_added: None,
        diff_removed: None,
        commits_ahead: None,
        commits_behind: None,
        trunk: Some("main".to_owned()),
        root_lane,
        inactive: None,
        clean: None,
        landed: None,
        trunk_sync: Some(WorktreeTrunkSync::Diverged),
        pr_state: None,
        pr_queue: None,
        pr_conflicting: false,
        ci: None,
        pr_number: None,
        pr_url: None,
        pr_stack: Default::default(),
    }
}

fn inbox_fixture_process(
    id: &str,
    pane_num: u32,
    name: &str,
    root: &Path,
    last_activity: Timestamp,
    state: ProcessState,
) -> SidebarRow {
    SidebarRow {
        id: id.to_owned(),
        name: name.to_owned(),
        pane: Some(
            serde_json::from_value(serde_json::json!({
                "pane_id": pane(pane_num),
                "session_name": SESSION,
            }))
            .expect("fixture process pane ref"),
        ),
        worktree_path: Some(root.display().to_string()),
        checkout: None,
        worktree_branch: Some("main".to_owned()),
        channel: None,
        lane: None,
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity,
        card: RowCard::Process(ProcessCard {
            state,
            ..Default::default()
        }),
    }
}

fn inbox_room_snapshot(now: Timestamp) -> SidebarSnapshot {
    let root = PathBuf::from("/workspace/main");
    let wt_engine = PathBuf::from("/workspace/worktrees/engine-dedup");
    let wt_stage = PathBuf::from("/workspace/worktrees/stage-file");
    let wt_seams = PathBuf::from("/workspace/worktrees/palette-seams");
    let wt_compact = PathBuf::from("/workspace/worktrees/compact-strand");
    let wt_account = PathBuf::from("/workspace/worktrees/account-facts");

    let (mut level_row, mut level_agent) = inbox_fixture_agent(
        "level-kernel",
        2,
        "claude",
        "level-kernel",
        AgentStatus::Waiting,
        true,
        inbox_mins_ago(now, 4),
        AgentCard {
            ask_detail: Some("Bash: cargo xtask check --all".to_owned()),
            description: Some("palette overhaul".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_mins_ago(now, 37)),
            ..Default::default()
        },
    );
    level_row.worktree_branch = Some("main".to_owned());
    level_agent.worktree_path = Some(root.display().to_string());
    level_agent.open_ask = Some(OpenAsk {
        id: AskId::new(),
        kind: AskKind::Permission,
        detail: Some("Bash: cargo xtask check --all".to_owned()),
        extra_questions: 0,
        native_key: None,
        granted_mode: None,
        since: inbox_mins_ago(now, 4),
        permission_tool: None,
        plan_excerpt: None,
    });

    let mut witty_card = AgentCard {
        turn_error_label: Some("API Error: 529 overloaded".to_owned()),
        description: Some("triage hooks".to_owned()),
        model: Some("Opus 5.5".to_owned()),
        effort: Some("high".to_owned()),
        registered_at: Some(inbox_mins_ago(now, 30)),
        ..Default::default()
    };
    witty_card.usage = rimz::testkit::usage_percent(17);
    let (mut witty_row, mut witty_agent) = inbox_fixture_agent(
        "witty-lens",
        3,
        "claude",
        "witty-lens",
        AgentStatus::Failed,
        false,
        inbox_mins_ago(now, 9),
        witty_card,
    );
    witty_row.worktree_branch = Some("main".to_owned());
    witty_agent.worktree_path = Some(root.display().to_string());

    let (mut sure_row, mut sure_agent) = inbox_fixture_agent(
        "sure-vista",
        4,
        "codex",
        "sure-vista",
        AgentStatus::Success,
        true,
        inbox_mins_ago(now, 18),
        AgentCard {
            description: Some("m2 anchors".to_owned()),
            ..Default::default()
        },
    );
    sure_row.worktree_branch = Some("main".to_owned());
    sure_agent.worktree_path = Some(root.display().to_string());

    let (mut even_row, mut even_agent) = inbox_fixture_agent(
        "even-glyph",
        5,
        "codex",
        "even-glyph",
        AgentStatus::Success,
        true,
        inbox_mins_ago(now, 25),
        AgentCard {
            description: Some("m1 anchors".to_owned()),
            ..Default::default()
        },
    );
    even_row.worktree_branch = Some("main".to_owned());
    even_agent.worktree_path = Some(root.display().to_string());

    let (mut ux_row, mut ux_agent) = inbox_fixture_agent(
        "ux-palette-r4",
        1,
        "claude",
        "ux-palette-r4",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("palette UX round 4".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_mins_ago(now, 50)),
            ..Default::default()
        },
    );
    ux_row.worktree_branch = Some("main".to_owned());
    ux_agent.worktree_path = Some(root.display().to_string());

    let (mut early_row, mut early_agent) = inbox_fixture_agent(
        "early-flare",
        6,
        "claude",
        "early-flare",
        AgentStatus::Success,
        false,
        inbox_hours_ago(now, 1),
        AgentCard {
            description: Some("palette pop-up brief".to_owned()),
            ..Default::default()
        },
    );
    early_row.worktree_branch = Some("main".to_owned());
    early_agent.worktree_path = Some(root.display().to_string());

    let (mut open_row, mut open_agent) = inbox_fixture_agent(
        "open-river",
        7,
        "claude",
        "open-river",
        AgentStatus::Idle,
        false,
        inbox_hours_ago(now, 2),
        AgentCard {
            description: Some("stage the file split".to_owned()),
            hibernating: true,
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_hours_ago(now, 3)),
            ..Default::default()
        },
    );
    open_row.worktree_branch = Some("main".to_owned());
    open_agent.worktree_path = Some(root.display().to_string());

    let (mut stable_row, mut stable_agent) = inbox_fixture_agent(
        "stable-module",
        8,
        "claude",
        "stable-module",
        AgentStatus::Sleeping,
        false,
        inbox_mins_ago(now, 49),
        AgentCard {
            description: Some("wakes when pr[target-pruned]".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_hours_ago(now, 1)),
            ..Default::default()
        },
    );
    stable_row.worktree_branch = Some("main".to_owned());
    stable_agent.worktree_path = Some(root.display().to_string());

    let sh_row = inbox_fixture_process(
        "proc-sh",
        9,
        "sh",
        &root,
        inbox_mins_ago(now, 15),
        ProcessState::Idle,
    );

    let (mut tidy_row, mut tidy_agent) = inbox_fixture_agent(
        "tidy-valley",
        10,
        "claude",
        "tidy-valley",
        AgentStatus::Waiting,
        false,
        inbox_mins_ago(now, 11),
        AgentCard {
            description: Some("cli engine debt".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_mins_ago(now, 24)),
            delegated_wait: Some(DelegatedWait {
                child_id: "explore-3".to_owned(),
                kind: AgentKind::new_unchecked("claude"),
                handle: "explore-3".to_owned(),
                pane: None,
                start: DelegatedWaitStart::Unknown,
                detail: None,
                own_turn_running: false,
            }),
            ..Default::default()
        },
    );
    tidy_row.worktree_path = Some(wt_engine.display().to_string());
    tidy_row.worktree_branch = Some("engine-dedup".to_owned());
    tidy_agent.worktree_path = Some(wt_engine.display().to_string());

    let (mut kind_row, mut kind_agent) = inbox_fixture_agent(
        "kind-cloud",
        11,
        "claude",
        "kind-cloud",
        AgentStatus::Paused,
        true,
        inbox_mins_ago(now, 6),
        AgentCard {
            turn_error_label: Some("usage limit; resets 14:00".to_owned()),
            description: Some("pause test".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_mins_ago(now, 40)),
            ..Default::default()
        },
    );
    kind_row.worktree_path = Some(wt_stage.display().to_string());
    kind_row.worktree_branch = Some("stage-file".to_owned());
    kind_agent.worktree_path = Some(wt_stage.display().to_string());

    let (mut deft_row, mut deft_agent) = inbox_fixture_agent(
        "deft-forge",
        12,
        "codex",
        "deft-forge",
        AgentStatus::Idle,
        false,
        inbox_hours_ago(now, 3),
        AgentCard {
            description: Some("ralph schema".to_owned()),
            ..Default::default()
        },
    );
    deft_row.worktree_path = Some(wt_stage.display().to_string());
    deft_row.worktree_branch = Some("stage-file".to_owned());
    deft_agent.worktree_path = Some(wt_stage.display().to_string());

    let (mut coder_row, mut coder_agent) = inbox_fixture_agent(
        "coder",
        13,
        "claude",
        "coder",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("m2 palette seams".to_owned()),
            team: Some("forge".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_mins_ago(now, 45)),
            ..Default::default()
        },
    );
    coder_row.worktree_path = Some(wt_seams.display().to_string());
    coder_row.worktree_branch = Some("palette-seams".to_owned());
    coder_agent.worktree_path = Some(wt_seams.display().to_string());
    coder_agent.team = Some("forge".to_owned());
    coder_agent.role = Some("coder".to_owned());

    let (mut scout_row, mut scout_agent) = inbox_fixture_agent(
        "scout",
        14,
        "claude",
        "scout",
        AgentStatus::Idle,
        false,
        inbox_mins_ago(now, 12),
        AgentCard {
            description: Some("map draft.rs callers".to_owned()),
            team: Some("forge".to_owned()),
            ..Default::default()
        },
    );
    scout_row.worktree_path = Some(wt_seams.display().to_string());
    scout_row.worktree_branch = Some("palette-seams".to_owned());
    scout_agent.worktree_path = Some(wt_seams.display().to_string());
    scout_agent.team = Some("forge".to_owned());
    scout_agent.role = Some("scout".to_owned());

    let (mut hardy_row, mut hardy_agent) = inbox_fixture_agent(
        "hardy-badge",
        15,
        "codex",
        "hardy-badge",
        AgentStatus::Idle,
        false,
        inbox_hours_ago(now, 48),
        AgentCard {
            description: Some("ralph usable".to_owned()),
            ..Default::default()
        },
    );
    hardy_row.worktree_path = Some(wt_account.display().to_string());
    hardy_row.worktree_branch = Some("account-facts".to_owned());
    hardy_agent.worktree_path = Some(wt_account.display().to_string());

    let mut g_main = inbox_fixture_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![
            level_row, witty_row, ux_row, sure_row, even_row, early_row, open_row, stable_row,
            sh_row,
        ],
    );
    g_main.place = Some(SidebarPlace {
        path: root.clone(),
        foreign: false,
    });
    g_main.ci = Some(WorktreeCi::Passing);

    let mut g_engine = inbox_fixture_group(
        "channel:engine-dedup",
        "engine-dedup",
        Some("engine-dedup"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![tidy_row],
    );
    g_engine.place = Some(SidebarPlace {
        path: wt_engine.clone(),
        foreign: false,
    });

    let mut g_stage = inbox_fixture_group(
        "channel:stage-file",
        "stage-file",
        Some("stage-file"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![kind_row, deft_row],
    );
    g_stage.place = Some(SidebarPlace {
        path: wt_stage.clone(),
        foreign: false,
    });
    g_stage.ci = Some(WorktreeCi::Passing);
    g_stage.pr_number = Some(2146);
    g_stage.pr_state = Some(WorktreePrState::Open);

    let mut g_seams = inbox_fixture_group(
        "channel:palette-seams",
        "palette-seams",
        Some("palette-seams"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![coder_row, scout_row],
    );
    g_seams.place = Some(SidebarPlace {
        path: wt_seams.clone(),
        foreign: false,
    });
    g_seams.team = Some("forge".to_owned());
    g_seams.ci = Some(WorktreeCi::Pending);
    g_seams.pr_number = Some(2231);
    g_seams.pr_state = Some(WorktreePrState::Open);

    let mut g_compact = inbox_fixture_group(
        "channel:compact-strand",
        "compact-strand",
        Some("compact-strand"),
        SidebarWorktreeKind::Worktree,
        false,
        Vec::new(),
    );
    g_compact.place = Some(SidebarPlace {
        path: wt_compact.clone(),
        foreign: false,
    });
    g_compact.ci = Some(WorktreeCi::Failing);
    g_compact.pr_number = Some(2149);
    g_compact.pr_state = Some(WorktreePrState::Open);
    g_compact.pr_conflicting = true;

    let mut g_account = inbox_fixture_group(
        "channel:account-facts",
        "account-facts",
        Some("account-facts"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![hardy_row],
    );
    g_account.place = Some(SidebarPlace {
        path: wt_account.clone(),
        foreign: false,
    });
    g_account.inactive = Some(SidebarInactive::Landed);
    g_account.landed = Some(true);
    g_account.ci = Some(WorktreeCi::Passing);
    g_account.pr_number = Some(2140);
    g_account.pr_state = Some(WorktreePrState::Merged);

    let mut channels = BTreeMap::new();
    channels.insert(wt_engine, "engine-dedup".to_owned());
    channels.insert(wt_stage, "stage-file".to_owned());
    channels.insert(wt_seams, "palette-seams".to_owned());
    channels.insert(wt_compact, "compact-strand".to_owned());
    channels.insert(wt_account, "account-facts".to_owned());

    let ws = WorkspaceId::from_project_root(&root);
    let mut snap = SidebarSnapshot::build_with_agents(
        ws,
        vec![
            level_agent,
            witty_agent,
            ux_agent,
            sure_agent,
            even_agent,
            early_agent,
            open_agent,
            stable_agent,
            tidy_agent,
            kind_agent,
            deft_agent,
            coder_agent,
            scout_agent,
            hardy_agent,
        ],
        now,
    );
    snap.agent_panes = snap
        .agents
        .iter()
        .filter_map(|agent| {
            let pane_id = agent.pane.as_ref()?.pane_id.clone();
            Some(rimz::store::snapshot::PaneAgent {
                checkout: agent.lane_checkout().map(ToOwned::to_owned),
                root_lane: agent.in_trunk(),
                lane: agent.lane.clone(),
                kind: agent.kind.clone(),
                kind_ordinal: agent.kind_ordinal,
                name: agent.name.clone(),
                name_explicit: agent.name_explicit,
                profile: agent.profile.clone(),
                role: agent.role.clone(),
                channel: agent.channel.clone(),
                agent_id: Some(agent.agent_id.clone()),
                pane_id,
                pane_pid: None,
                worktree_path: agent.worktree_path.clone(),
                worktree_branch: agent.worktree_branch.clone(),
            })
        })
        .collect::<Vec<_>>()
        .into();
    snap.project_root = Some(root);
    snap.worktree_channels = channels;
    snap.worktree_groups = vec![g_main, g_engine, g_stage, g_seams, g_compact, g_account].into();
    snap
}

fn inbox_state(snap: &SidebarSnapshot, opener: Option<PaneId>, now: Timestamp) -> PaletteState {
    let mut state = PaletteState::new(Mode::Cards, opener, SESSION);
    state.refresh_room_at(
        room_roster_with_root_at(snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    state
}

fn build_agents_inbox() -> PaletteState {
    let now = inbox_fixture_now();
    let snap = inbox_room_snapshot(now);
    inbox_state(&snap, Some(pane(1)), now)
}

fn build_agents_inbox_permission() -> PaletteState {
    let mut state = build_agents_inbox();
    select_label(&mut state, "@level-kernel");
    state
}

fn build_agents_inbox_none() -> PaletteState {
    let now = inbox_fixture_now();
    let root = PathBuf::from("/workspace/main");
    let wt_stage = PathBuf::from("/workspace/worktrees/stage-file");
    let wt_seams = PathBuf::from("/workspace/worktrees/palette-seams");

    let (mut ux_row, ux_agent) = inbox_fixture_agent(
        "ux-palette-r4",
        1,
        "claude",
        "ux-palette-r4",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("palette UX round 4".to_owned()),
            ..Default::default()
        },
    );
    ux_row.worktree_branch = Some("main".to_owned());

    let (mut early_row, early_agent) = inbox_fixture_agent(
        "early-flare",
        6,
        "claude",
        "early-flare",
        AgentStatus::Success,
        false,
        inbox_hours_ago(now, 1),
        AgentCard {
            description: Some("palette pop-up brief".to_owned()),
            ..Default::default()
        },
    );
    early_row.worktree_branch = Some("main".to_owned());

    let (mut open_row, open_agent) = inbox_fixture_agent(
        "open-river",
        7,
        "claude",
        "open-river",
        AgentStatus::Idle,
        false,
        inbox_hours_ago(now, 2),
        AgentCard {
            description: Some("stage the file split".to_owned()),
            ..Default::default()
        },
    );
    open_row.worktree_branch = Some("main".to_owned());

    let (mut stable_row, stable_agent) = inbox_fixture_agent(
        "stable-module",
        8,
        "claude",
        "stable-module",
        AgentStatus::Sleeping,
        false,
        inbox_mins_ago(now, 49),
        AgentCard {
            description: Some("wakes when pr[target-pruned]".to_owned()),
            ..Default::default()
        },
    );
    stable_row.worktree_branch = Some("main".to_owned());

    let sh_row = inbox_fixture_process(
        "proc-sh",
        9,
        "sh",
        &root,
        inbox_mins_ago(now, 15),
        ProcessState::Idle,
    );

    let (mut deft_row, deft_agent) = inbox_fixture_agent(
        "deft-forge",
        12,
        "codex",
        "deft-forge",
        AgentStatus::Idle,
        false,
        inbox_hours_ago(now, 3),
        AgentCard {
            description: Some("ralph schema".to_owned()),
            ..Default::default()
        },
    );
    deft_row.worktree_path = Some(wt_stage.display().to_string());
    deft_row.worktree_branch = Some("stage-file".to_owned());

    let (mut coder_row, mut coder_agent) = inbox_fixture_agent(
        "coder",
        13,
        "claude",
        "coder",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("m2 palette seams".to_owned()),
            team: Some("forge".to_owned()),
            ..Default::default()
        },
    );
    coder_row.worktree_path = Some(wt_seams.display().to_string());
    coder_row.worktree_branch = Some("palette-seams".to_owned());
    coder_agent.team = Some("forge".to_owned());
    coder_agent.role = Some("coder".to_owned());

    let (mut scout_row, mut scout_agent) = inbox_fixture_agent(
        "scout",
        14,
        "claude",
        "scout",
        AgentStatus::Idle,
        false,
        inbox_mins_ago(now, 12),
        AgentCard {
            description: Some("map draft.rs callers".to_owned()),
            team: Some("forge".to_owned()),
            ..Default::default()
        },
    );
    scout_row.worktree_path = Some(wt_seams.display().to_string());
    scout_row.worktree_branch = Some("palette-seams".to_owned());
    scout_agent.team = Some("forge".to_owned());
    scout_agent.role = Some("scout".to_owned());

    let mut g_main = inbox_fixture_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![ux_row, early_row, open_row, stable_row, sh_row],
    );
    g_main.place = Some(SidebarPlace {
        path: root.clone(),
        foreign: false,
    });
    g_main.ci = Some(WorktreeCi::Passing);

    let mut g_stage = inbox_fixture_group(
        "channel:stage-file",
        "stage-file",
        Some("stage-file"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![deft_row],
    );
    g_stage.place = Some(SidebarPlace {
        path: wt_stage.clone(),
        foreign: false,
    });
    g_stage.ci = Some(WorktreeCi::Passing);
    g_stage.pr_number = Some(2146);
    g_stage.pr_state = Some(WorktreePrState::Open);

    let mut g_seams = inbox_fixture_group(
        "channel:palette-seams",
        "palette-seams",
        Some("palette-seams"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![coder_row, scout_row],
    );
    g_seams.place = Some(SidebarPlace {
        path: wt_seams.clone(),
        foreign: false,
    });
    g_seams.team = Some("forge".to_owned());
    g_seams.ci = Some(WorktreeCi::Pending);
    g_seams.pr_number = Some(2231);
    g_seams.pr_state = Some(WorktreePrState::Open);

    let mut channels = BTreeMap::new();
    channels.insert(wt_stage, "stage-file".to_owned());
    channels.insert(wt_seams, "palette-seams".to_owned());

    let ws = WorkspaceId::from_project_root(&root);
    let mut snap = SidebarSnapshot::build_with_agents(
        ws,
        vec![
            ux_agent,
            early_agent,
            open_agent,
            stable_agent,
            deft_agent,
            coder_agent,
            scout_agent,
        ],
        now,
    );
    snap.project_root = Some(root);
    snap.worktree_channels = channels;
    snap.worktree_groups = vec![g_main, g_stage, g_seams].into();
    inbox_state(&snap, Some(pane(1)), now)
}

fn build_agents_inbox_opener_waits() -> PaletteState {
    let now = inbox_fixture_now();
    let snap = inbox_room_snapshot(now);
    inbox_state(&snap, Some(pane(10)), now)
}

fn build_agents_inbox_child_asks() -> PaletteState {
    let now = inbox_fixture_now();
    let mut snap = inbox_room_snapshot(now);
    let wt_engine = PathBuf::from("/workspace/worktrees/engine-dedup");
    let child_ask_at = inbox_mins_ago(now, 6);

    let (_, mut explore_agent) = inbox_fixture_agent(
        "explore-3",
        16,
        "claude",
        "explore-3",
        AgentStatus::Waiting,
        false,
        child_ask_at,
        AgentCard::default(),
    );
    explore_agent.parent_agent_id = Some("tidy-valley".into());
    explore_agent.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    explore_agent.launch_depth = Some(1);
    explore_agent.worktree_path = Some(wt_engine.display().to_string());
    explore_agent.worktree_branch = Some("engine-dedup".to_owned());
    explore_agent.description = Some("map cli engine callers".to_owned());
    explore_agent.model = Some("Opus 5.5".to_owned());
    explore_agent.effort = Some("high".to_owned());
    explore_agent.registered_at = Some(inbox_mins_ago(now, 14));
    explore_agent.open_ask = Some(OpenAsk {
        id: AskId::new(),
        kind: AskKind::Question,
        detail: Some("waiting for input".to_owned()),
        extra_questions: 0,
        native_key: None,
        granted_mode: None,
        since: child_ask_at,
        permission_tool: None,
        plan_excerpt: None,
    });
    std::sync::Arc::make_mut(&mut snap.agents).push(explore_agent);

    let explore_sub = SidebarSubAgent {
        id: "explore-3".to_owned(),
        kind: AgentKind::new_unchecked("claude"),
        pane: Some(pane(16)),
        prior_turn: false,
        reopenable: false,
        name: "explore-3".to_owned(),
        petname: Some("explore-3".to_owned()),
        provider_native: false,
        status: AgentStatus::Waiting,
        outcome: None,
        stalled: false,
        compacting: false,
        phase: rimz::agents::TurnPhase::Idle,
        turn_error_label: None,
        task: None,
        first_prompt: None,
        profile: None,
        lane: None,
        model: Some("Opus 5.5".to_owned()),
        fast: false,
        effort: Some("high".to_owned()),
        description: Some("map cli engine callers".to_owned()),
        tokens: None,
        context_window: None,
        compaction_count: 0,
        cost_usd: None,
        elapsed_secs: None,
        started_at: Some(inbox_mins_ago(now, 14)),
        finished_at: None,
        rested_at: None,
        last_activity: child_ask_at,
        quiet_since: None,
        registered_at: Some(inbox_mins_ago(now, 14)),
    };

    for group in std::sync::Arc::make_mut(&mut snap.worktree_groups) {
        if group.key == "channel:engine-dedup" {
            for row in std::sync::Arc::make_mut(&mut group.rows) {
                if row.id == "tidy-valley"
                    && let Some(card) = row.as_agent_mut()
                {
                    card.delegated_wait = Some(DelegatedWait {
                        child_id: "explore-3".to_owned(),
                        kind: AgentKind::new_unchecked("claude"),
                        handle: "explore-3".to_owned(),
                        pane: Some(pane(16)),
                        start: DelegatedWaitStart::Fixed(child_ask_at),
                        detail: Some("waiting for input".to_owned()),
                        own_turn_running: false,
                    });
                    card.sub_agents.push(explore_sub.clone());
                }
            }
        }
    }

    inbox_state(&snap, Some(pane(1)), now)
}

fn build_agents_landed_fresh_lane() -> PaletteState {
    let now = inbox_fixture_now();
    let root = PathBuf::from("/workspace/main");
    let wt_fresh = PathBuf::from("/workspace/worktrees/fresh-lane");
    let wt_lane_a = PathBuf::from("/workspace/worktrees/lane-a");
    let wt_old = PathBuf::from("/workspace/worktrees/lane-old");
    let wt_merged = PathBuf::from("/workspace/worktrees/account-facts");

    let (mut spare_row, mut spare_agent) = inbox_fixture_agent(
        "spare-agent",
        1,
        "claude",
        "spare-agent",
        AgentStatus::Idle,
        false,
        inbox_mins_ago(now, 1),
        AgentCard {
            description: Some("spare live agent for actions".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_mins_ago(now, 12)),
            ..Default::default()
        },
    );
    spare_row.worktree_branch = Some("main".to_owned());
    spare_agent.worktree_path = Some(root.display().to_string());

    let (mut fresh_row, mut fresh_agent) = inbox_fixture_agent(
        "work-b",
        2,
        "claude",
        "work-b",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("working in fresh-lane".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_mins_ago(now, 4)),
            ..Default::default()
        },
    );
    fresh_row.worktree_path = Some(wt_fresh.display().to_string());
    fresh_row.worktree_branch = Some("fresh-lane".to_owned());
    fresh_agent.worktree_path = Some(wt_fresh.display().to_string());

    let (mut lane_a_row, mut lane_a_agent) = inbox_fixture_agent(
        "work-a",
        3,
        "claude",
        "work-a",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("working in lane-a".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_mins_ago(now, 9)),
            ..Default::default()
        },
    );
    lane_a_row.worktree_path = Some(wt_lane_a.display().to_string());
    lane_a_row.worktree_branch = Some("lane-a".to_owned());
    lane_a_agent.worktree_path = Some(wt_lane_a.display().to_string());

    let (mut old_row, mut old_agent) = inbox_fixture_agent(
        "quiet-pine",
        4,
        "codex",
        "quiet-pine",
        AgentStatus::Idle,
        false,
        inbox_hours_ago(now, 2),
        AgentCard {
            description: Some("closed prototype".to_owned()),
            ..Default::default()
        },
    );
    old_row.worktree_path = Some(wt_old.display().to_string());
    old_row.worktree_branch = Some("lane-old".to_owned());
    old_agent.worktree_path = Some(wt_old.display().to_string());

    let (mut hardy_row, mut hardy_agent) = inbox_fixture_agent(
        "hardy-cedar",
        5,
        "codex",
        "hardy-cedar",
        AgentStatus::Success,
        false,
        inbox_hours_ago(now, 3),
        AgentCard {
            description: Some("account facts split".to_owned()),
            ..Default::default()
        },
    );
    hardy_row.worktree_path = Some(wt_merged.display().to_string());
    hardy_row.worktree_branch = Some("account-facts".to_owned());
    hardy_agent.worktree_path = Some(wt_merged.display().to_string());

    let mut g_main = inbox_fixture_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![spare_row],
    );
    g_main.place = Some(SidebarPlace {
        path: root.clone(),
        foreign: false,
    });
    g_main.landed = Some(true);
    g_main.trunk_sync = Some(WorktreeTrunkSync::Pristine);

    let mut g_fresh = inbox_fixture_group(
        "channel:fresh-lane",
        "fresh-lane",
        Some("fresh-lane"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![fresh_row],
    );
    g_fresh.place = Some(SidebarPlace {
        path: wt_fresh.clone(),
        foreign: false,
    });
    g_fresh.landed = Some(true);
    g_fresh.trunk_sync = Some(WorktreeTrunkSync::Pristine);

    let mut g_lane_a = inbox_fixture_group(
        "channel:lane-a",
        "lane-a",
        Some("lane-a"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![lane_a_row],
    );
    g_lane_a.place = Some(SidebarPlace {
        path: wt_lane_a.clone(),
        foreign: false,
    });
    g_lane_a.landed = Some(true);
    g_lane_a.trunk_sync = Some(WorktreeTrunkSync::Diverged);

    let mut g_old = inbox_fixture_group(
        "channel:lane-old",
        "lane-old",
        Some("lane-old"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![old_row],
    );
    g_old.place = Some(SidebarPlace {
        path: wt_old.clone(),
        foreign: false,
    });
    g_old.inactive = Some(SidebarInactive::Landed);
    g_old.landed = Some(true);
    g_old.trunk_sync = Some(WorktreeTrunkSync::Pristine);
    g_old.pr_number = Some(2141);
    g_old.pr_state = Some(WorktreePrState::Closed);

    let mut g_merged = inbox_fixture_group(
        "channel:account-facts",
        "account-facts",
        Some("account-facts"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![hardy_row],
    );
    g_merged.place = Some(SidebarPlace {
        path: wt_merged.clone(),
        foreign: false,
    });
    g_merged.inactive = Some(SidebarInactive::Landed);
    g_merged.landed = Some(true);
    g_merged.trunk_sync = Some(WorktreeTrunkSync::Merged);
    g_merged.ci = Some(WorktreeCi::Passing);
    g_merged.pr_number = Some(2140);
    g_merged.pr_state = Some(WorktreePrState::Merged);

    let mut channels = BTreeMap::new();
    channels.insert(wt_fresh, "fresh-lane".to_owned());
    channels.insert(wt_lane_a, "lane-a".to_owned());
    channels.insert(wt_old, "lane-old".to_owned());
    channels.insert(wt_merged, "account-facts".to_owned());

    let ws = WorkspaceId::from_project_root(&root);
    let mut snap = SidebarSnapshot::build_with_agents(
        ws,
        vec![
            spare_agent,
            fresh_agent,
            lane_a_agent,
            old_agent,
            hardy_agent,
        ],
        now,
    );
    snap.project_root = Some(root);
    snap.worktree_channels = channels;
    snap.worktree_groups = vec![g_main, g_fresh, g_lane_a, g_old, g_merged].into();
    let mut state = inbox_state(&snap, Some(pane(1)), now);
    select_label(&mut state, "@work-b");
    state
}

fn closed_fixture_agent(
    session_id: &str,
    kind: &str,
    name: &str,
    worktree_path: &str,
    branch: &str,
    description: &str,
    ended_at: Timestamp,
) -> AgentState {
    let mut agent = rimz::testkit::agent_state(kind, session_id, ended_at);
    agent.name = Some(name.to_owned());
    agent.name_explicit = true;
    agent.kind_ordinal = None;
    agent.status = AgentStatus::Idle;
    agent.ended_at = Some(ended_at);
    agent.last_activity = ended_at;
    agent.pane = None;
    agent.worktree_path = Some(worktree_path.to_owned());
    agent.worktree_branch = Some(branch.to_owned());
    agent.description = Some(description.to_owned());
    rimz::testkit::set_own_lane(&mut agent);
    agent
}

fn filter_closed_fixture(
    live: &SidebarSnapshot,
    audit_agents: Vec<AgentState>,
    now: Timestamp,
    missing_dirs: &[&str],
) -> Vec<ClosedRow> {
    let audit = SidebarSnapshot::build_with_agents(live.workspace_id.clone(), audit_agents, now);
    let closed_agents = closed::filter(
        &audit,
        live,
        &AddressContext {
            channel: None,
            origin: ChannelOrigin::Stamped,
        },
        now,
        Duration::from_secs(7 * 24 * 3600),
        |path| {
            live.worktree_channels.get(path).cloned().or_else(|| {
                let prefix = Path::new("/workspace/worktrees");
                path.strip_prefix(prefix)
                    .ok()
                    .and_then(|rel| rel.to_str())
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
        },
        |path| !missing_dirs.iter().any(|gone| Path::new(gone) == path),
    );
    closed_agents
        .into_iter()
        .map(|agent| ClosedRow::new(agent, true))
        .collect()
}

fn inbox_closed_audit_agents(snap: &SidebarSnapshot, now: Timestamp) -> Vec<AgentState> {
    let mut reviewer = closed_fixture_agent(
        "rev-019a",
        "claude",
        "reviewer",
        "/workspace/worktrees/palette-seams",
        "palette-seams",
        "review palette seams PR",
        inbox_hours_ago(now, 2),
    );
    reviewer.team = Some("forge".to_owned());
    reviewer.role = Some("reviewer".to_owned());
    reviewer.channel = Some("palette-seams".to_owned());
    reviewer.model = Some("Opus 5.5".to_owned());
    reviewer.effort = Some("high".to_owned());

    let mut solo = closed_fixture_agent(
        "8c4f1a2d-7e90-4b3c-9a1f-5d2e8c7b6a4f",
        "codex",
        "round-brook",
        "/workspace/main",
        "main",
        "probe tmux focus wait",
        inbox_hours_ago(now, 5),
    );
    solo.model = Some("gpt-5.4".to_owned());
    solo.effort = Some("medium".to_owned());

    let mut child = closed_fixture_agent(
        "0b7d93c1-4e5a-4c1f-9d2e-6a8f1c2b3d4e",
        "claude",
        "explore-1",
        "/workspace/main",
        "main",
        "map sidebar consumers",
        inbox_hours_ago(now, 26),
    );
    child.parent_agent_id = Some("level-kernel".into());
    child.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
    child.launch_depth = Some(1);
    child.subagent_description = Some("map sidebar consumers".to_owned());

    let mut audit = Vec::new();
    if let Some(parent) = snap
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "level-kernel")
    {
        audit.push(parent.clone());
    }
    audit.push(reviewer);
    audit.push(solo);
    audit.push(child);
    audit
}

fn select_closed_session(state: &mut PaletteState, session: &str) {
    let idx = state
        .entries()
        .iter()
        .position(|entry| entry.closed_session.as_deref() == Some(session))
        .unwrap_or_else(|| panic!("missing closed entry for session {session}"));
    state.selected = idx;
}

fn inbox_state_with_closed() -> PaletteState {
    let now = inbox_fixture_now();
    let snap = inbox_room_snapshot(now);
    let mut state = inbox_state(&snap, Some(pane(1)), now);
    let rows = filter_closed_fixture(&snap, inbox_closed_audit_agents(&snap, now), now, &[]);
    state.set_closed_state(ClosedState::Ready(rows));
    state
}

fn compact_closed_host_state(now: Timestamp) -> (SidebarSnapshot, PaletteState) {
    let root = PathBuf::from("/workspace/main");
    let (mut ux_row, ux_agent) = inbox_fixture_agent(
        "ux-palette-r4",
        1,
        "claude",
        "ux-palette-r4",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("palette UX round 4".to_owned()),
            ..Default::default()
        },
    );
    ux_row.worktree_branch = Some("main".to_owned());
    let (mut deft_row, deft_agent) = inbox_fixture_agent(
        "deft-forge",
        12,
        "codex",
        "deft-forge",
        AgentStatus::Idle,
        false,
        inbox_hours_ago(now, 3),
        AgentCard {
            description: Some("ralph schema".to_owned()),
            ..Default::default()
        },
    );
    deft_row.worktree_branch = Some("main".to_owned());
    let mut g_main = inbox_fixture_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![ux_row, deft_row],
    );
    g_main.place = Some(SidebarPlace {
        path: root.clone(),
        foreign: false,
    });
    g_main.ci = Some(WorktreeCi::Passing);
    let ws = WorkspaceId::from_project_root(&root);
    let mut snap = SidebarSnapshot::build_with_agents(ws, vec![ux_agent, deft_agent], now);
    snap.project_root = Some(root);
    snap.worktree_groups = vec![g_main].into();
    let state = inbox_state(&snap, Some(pane(1)), now);
    (snap, state)
}

fn build_agents_closed_seat() -> PaletteState {
    let mut state = inbox_state_with_closed();
    select_closed_session(&mut state, "rev-019a");
    state
}

fn build_agents_closed_solo() -> PaletteState {
    let mut state = inbox_state_with_closed();
    select_closed_session(&mut state, "8c4f1a2d-7e90-4b3c-9a1f-5d2e8c7b6a4f");
    state
}

fn build_agents_closed_child() -> PaletteState {
    let mut state = inbox_state_with_closed();
    select_closed_session(&mut state, "0b7d93c1-4e5a-4c1f-9d2e-6a8f1c2b3d4e");
    state
}

fn build_agents_closed_capped() -> PaletteState {
    let now = inbox_fixture_now();
    let snap = inbox_room_snapshot(now);
    let mut state = inbox_state(&snap, Some(pane(1)), now);
    let audit: Vec<AgentState> = (1..=37)
        .map(|idx| {
            closed_fixture_agent(
                &format!("closed-sess-{idx:02}"),
                if idx % 2 == 0 { "codex" } else { "claude" },
                &format!("closed-agent-{idx:02}"),
                "/workspace/main",
                "main",
                &format!("task batch {idx}"),
                inbox_hours_ago(now, idx * 2),
            )
        })
        .collect();
    let rows = filter_closed_fixture(&snap, audit, now, &[]);
    assert_eq!(rows.len(), 37, "closed-capped fixture must build 37 rows");
    state.set_closed_state(ClosedState::Ready(rows));
    select_closed_session(&mut state, "closed-sess-01");
    state
}

fn build_agents_closed_reopening() -> PaletteState {
    let mut state = build_agents_closed_solo();
    let KeyOutcome::ResumeLaunch(pending) =
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("agents.closed-reopening must dispatch reopen launch");
    };
    state.begin_launch(pending.summary);
    state.tick_launch(Duration::from_millis(200), 0);
    state
}

fn build_agents_closed_refused() -> PaletteState {
    let mut state = build_agents_closed_solo();
    let KeyOutcome::ResumeLaunch(pending) =
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("agents.closed-refused must dispatch reopen launch");
    };
    state.begin_launch(pending.summary);
    let raw_stderr =
        "codex account work is not logged in; run `rimz agents login codex` to sign in";
    let reason = classify_continue_reason(raw_stderr);
    state.finish_launch(LaunchChildOutcome::ContinueOutcome(Box::new(
        ContinueReport {
            kind: ContinueRunKind::Reopen {
                handle: "@round-brook".to_owned(),
                kind: "codex".to_owned(),
                is_child: false,
            },
            team: String::new(),
            lane: "main".to_owned(),
            opener_label: "@round-brook".to_owned(),
            seats: vec![ContinueSeatOutcome {
                seat: "@round-brook".to_owned(),
                focus_target: ContinueFocusTarget::Session {
                    id: "8c4f1a2d-7e90-4b3c-9a1f-5d2e8c7b6a4f".to_owned(),
                    handle: "@round-brook".to_owned(),
                    label: "@round-brook".to_owned(),
                    seat: None,
                    receipt_id: None,
                },
                kind: SeatOutcomeKind::NotReopened { reason },
            }],
            stop: ContinueStopKind::Failed {
                seat: "@round-brook".to_owned(),
                exit_code: Some(1),
                stderr: raw_stderr.to_owned(),
                unattempted: 0,
            },
        },
    )));
    state
}

fn build_agents_closed_worktree_gone() -> PaletteState {
    let now = inbox_fixture_now();
    let (snap, mut state) = compact_closed_host_state(now);
    let gone = closed_fixture_agent(
        "gone-wt-01",
        "claude",
        "bold-sprout",
        "/workspace/worktrees/old-probe",
        "old-probe",
        "old probe worktree",
        inbox_hours_ago(now, 14),
    );
    let rows = filter_closed_fixture(&snap, vec![gone], now, &["/workspace/worktrees/old-probe"]);
    state.set_closed_state(ClosedState::Ready(rows));
    select_closed_session(&mut state, "gone-wt-01");
    state
}

fn build_agents_closed_worktree_gone_notice() -> PaletteState {
    let mut state = build_agents_closed_worktree_gone();
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    state
}

fn build_agents_closed_no_session() -> PaletteState {
    let now = inbox_fixture_now();
    let (snap, mut state) = compact_closed_host_state(now);
    let unbacked = closed_fixture_agent(
        "unbacked-01",
        "claude",
        "calm-reef",
        "/workspace/main",
        "main",
        "session file pruned",
        inbox_hours_ago(now, 8),
    );
    let rows: Vec<ClosedRow> = filter_closed_fixture(&snap, vec![unbacked], now, &[])
        .into_iter()
        .map(|row| ClosedRow::new(row.agent, false))
        .collect();
    state.set_closed_state(ClosedState::Ready(rows));
    select_closed_session(&mut state, "unbacked-01");
    state
}

fn build_agents_closed_loading() -> PaletteState {
    let now = inbox_fixture_now();
    let (_snap, mut state) = compact_closed_host_state(now);
    state.set_closed_state(ClosedState::Loading);
    state
}

fn build_agents_closed_error() -> PaletteState {
    let now = inbox_fixture_now();
    let (_snap, mut state) = compact_closed_host_state(now);
    state.set_closed_state(ClosedState::Failed(
        "audit.db: permission denied".to_owned(),
    ));
    state
}

fn build_agents_no_cards_closed() -> PaletteState {
    let now = inbox_fixture_now();
    let root = PathBuf::from("/workspace/main");
    let mut snap =
        SidebarSnapshot::build_with_agents(WorkspaceId::from_project_root(&root), Vec::new(), now);
    snap.project_root = Some(root);
    let mut state = inbox_state(&snap, None, now);
    let audit = vec![
        closed_fixture_agent(
            "rev-019a",
            "claude",
            "reviewer",
            "/workspace/worktrees/palette-seams",
            "palette-seams",
            "review palette seams PR",
            inbox_hours_ago(now, 2),
        ),
        closed_fixture_agent(
            "8c4f1a2d-7e90-4b3c-9a1f-5d2e8c7b6a4f",
            "codex",
            "round-brook",
            "/workspace/main",
            "main",
            "probe tmux focus wait",
            inbox_hours_ago(now, 5),
        ),
    ];
    let rows = filter_closed_fixture(&snap, audit, now, &[]);
    state.set_closed_state(ClosedState::Ready(rows));
    state
}

fn build_agents_filter_team() -> PaletteState {
    let mut state = inbox_state_with_closed();
    state.set_query("forge".to_owned());
    select_label(&mut state, "@coder");
    state
}

fn build_agents_filter_closed_only() -> PaletteState {
    let mut state = inbox_state_with_closed();
    state.set_query("round-brook".to_owned());
    state
}

fn build_agents_no_match_loading() -> PaletteState {
    let mut state = build_agents_inbox();
    state.set_closed_state(ClosedState::Loading);
    state.set_query("zzq".to_owned());
    state
}

fn build_agents_scope_all() -> PaletteState {
    let mut state = build_agents_inbox();
    state.set_query("#".to_owned());
    state
}

fn build_agents_scope_filtered() -> PaletteState {
    let mut state = build_agents_inbox();
    state.set_query("#pal".to_owned());
    state
}

fn build_agents_rowless() -> PaletteState {
    let mut state = build_agents_inbox();
    let idx = state
        .entries()
        .iter()
        .position(|entry| entry.rowless_group.as_deref() == Some("channel:compact-strand"))
        .expect("compact-strand rowless entry");
    state.selected = idx;
    state
}

fn build_agents_hibernating() -> PaletteState {
    let mut state = build_agents_inbox();
    select_label(&mut state, "@open-river");
    state
}

fn build_agents_paused_unread() -> PaletteState {
    let mut state = build_agents_inbox();
    select_label(&mut state, "@kind-cloud");
    state
}

fn build_agents_sleeping() -> PaletteState {
    let mut state = build_agents_inbox();
    select_label(&mut state, "@stable-module");
    state
}

fn build_agents_process_stuck() -> PaletteState {
    let now = inbox_fixture_now();
    let root = PathBuf::from("/workspace/main");
    let (mut ux_row, ux_agent) = inbox_fixture_agent(
        "ux-palette-r4",
        1,
        "claude",
        "ux-palette-r4",
        AgentStatus::Running,
        false,
        now,
        AgentCard {
            description: Some("palette UX round 4".to_owned()),
            ..Default::default()
        },
    );
    ux_row.worktree_branch = Some("main".to_owned());
    let stuck_sh = inbox_fixture_process(
        "proc-sh",
        9,
        "sh",
        &root,
        inbox_mins_ago(now, 15),
        ProcessState::Stuck,
    );
    let mut g_main = inbox_fixture_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![ux_row, stuck_sh],
    );
    g_main.place = Some(SidebarPlace {
        path: root.clone(),
        foreign: false,
    });
    g_main.ci = Some(WorktreeCi::Passing);
    let ws = WorkspaceId::from_project_root(&root);
    let mut snap = SidebarSnapshot::build_with_agents(ws, vec![ux_agent], now);
    snap.project_root = Some(root);
    snap.worktree_groups = vec![g_main].into();
    let mut state = inbox_state(&snap, Some(pane(1)), now);
    select_label(&mut state, "sh");
    state
}

fn build_agents_headers_dropped() -> PaletteState {
    build_agents_inbox()
}

fn fixture_commands_keymap() -> RoomKeymap {
    const TOML: &str = "\
[room]
style = \"rimz\"
[keys]
keymap = \"rimz\"
[keys.bind.normal]
\"Alt+s\" = \"pane.split.down\"
\"Alt+v\" = \"pane.split.right\"
";
    toml::from_str::<MachineConfig>(TOML)
        .expect("static fixture commands keymap")
        .room_keymap()
}

fn fixture_native_keymap() -> RoomKeymap {
    const TOML: &str = "\
[room]
style = \"native\"
";
    toml::from_str::<MachineConfig>(TOML)
        .expect("static fixture native keymap")
        .room_keymap()
}

fn fixture_clean_rimz_keymap() -> RoomKeymap {
    const TOML: &str = "\
[room]
style = \"rimz\"
[keys]
keymap = \"rimz\"
";
    toml::from_str::<MachineConfig>(TOML)
        .expect("static fixture clean rimz keymap")
        .room_keymap()
}

fn fixture_tmux_keymap() -> RoomKeymap {
    const TOML: &str = "\
[room]
style = \"rimz\"
[keys]
keymap = \"tmux\"
";
    toml::from_str::<MachineConfig>(TOML)
        .expect("static fixture tmux keymap")
        .room_keymap()
}

fn fixture_room_keys_record(applied: &RoomKeymap) -> RoomKeysRecord {
    RoomKeysRecord {
        applied: AppliedKeymap {
            fingerprint: applied.fingerprint(),
            keymap_name: applied.keymap_name().map(str::to_owned),
            room_style: applied.room_style(),
            applied_at_ms: 1_700_000_000_000,
        },
        sent_fingerprint: None,
        sent_at_ms: None,
    }
}

fn fixture_settings_values_with_keymap(
    rimz_style: bool,
    keymap_name: Option<&str>,
) -> Vec<(&'static rimz::config::quick::QuickSetting, CurrentValue)> {
    QUICK_SETTINGS
        .iter()
        .map(|setting| {
            let value = match setting.key {
                "room.style" if rimz_style => CurrentValue::Set("rimz".to_owned()),
                "keys.keymap" => keymap_name
                    .map(|name| CurrentValue::Set(name.to_owned()))
                    .unwrap_or(CurrentValue::Unset),
                _ => CurrentValue::Unset,
            };
            (setting, value)
        })
        .collect()
}

fn fixture_command_history(now: Timestamp) -> Vec<CommandUse> {
    let min20 = inbox_mins_ago(now, 20);
    let hr2 = inbox_hours_ago(now, 2);
    let day1 = inbox_hours_ago(now, 24);
    let days5 = inbox_hours_ago(now, 120);
    vec![
        CommandUse {
            argv: vec!["worktree".to_owned(), "list".to_owned()],
            count: 11,
            first_used: days5,
            last_used: min20,
            current_score: 10.5,
        },
        CommandUse {
            argv: vec!["stats".to_owned(), "--window".to_owned(), "week".to_owned()],
            count: 6,
            first_used: days5,
            last_used: hr2,
            current_score: 5.8,
        },
        CommandUse {
            argv: vec!["doctor".to_owned()],
            count: 4,
            first_used: days5,
            last_used: day1,
            current_score: 3.4,
        },
    ]
}

fn fixture_worktree_candidates() -> Vec<CompleteCandidate> {
    let rows = [
        ("add-comments", "feat/add-comments"),
        ("age-clock-hour", "feat/age-clock-hour"),
        ("agent-transcript", "feat/agent-transcript"),
        ("agy-join", "feat/agy-join"),
        ("agy-limit-report", "feat/agy-limit-report"),
        ("agy-rest", "feat/agy-rest"),
        ("ask-checks", "feat/ask-checks"),
        ("board-seats", "feat/board-seats"),
        ("cache-clocks", "feat/cache-clocks"),
        ("ci-test-archive", "feat/ci-test-archive"),
        ("ci-testkit-split", "feat/ci-testkit-split"),
        ("stage-file", "feat/stage-file"),
    ];
    rows.into_iter()
        .map(|(value, branch)| CompleteCandidate {
            value: value.to_owned(),
            help: Some(branch.to_owned()),
            hidden: false,
        })
        .collect()
}

fn fixture_worktree_picker_snapshot(now: Timestamp) -> SidebarSnapshot {
    let root = PathBuf::from("/workspace/main");
    let specs: &[(&str, bool, Option<&str>, &[&str])] = &[
        ("add-comments", true, None, &["yagni"]),
        ("age-clock-hour", true, None, &["yagni"]),
        ("agent-transcript", true, None, &["triager"]),
        ("agy-join", true, Some("spot"), &[]),
        ("agy-limit-report", true, Some("forge"), &[]),
        ("agy-rest", false, None, &[]),
        (
            "ask-checks",
            false,
            None,
            &["reviewer", "a1", "a2", "a3", "a4", "a5"],
        ),
        ("board-seats", true, None, &["triager"]),
        ("cache-clocks", true, None, &["yagni"]),
        ("ci-test-archive", true, None, &["coder", "b1", "b2"]),
        ("ci-testkit-split", false, None, &["coder", "c1", "c2"]),
        ("stage-file", false, None, &["open-river"]),
    ];

    let mut groups = Vec::new();
    let mut agents = Vec::new();
    let mut channels = BTreeMap::new();
    let mut pane_num = 10u32;
    for (wt, landed, team, holders) in specs {
        let wt_path = PathBuf::from(format!("/workspace/worktrees/{wt}"));
        let lane: Lane = serde_json::from_value(serde_json::json!({
            "home": "worktree",
            "path": wt_path.display().to_string(),
        }))
        .expect("fixture worktree lane");
        let mut rows = Vec::new();
        for (idx, handle) in holders.iter().enumerate() {
            let id = format!("{wt}-{idx}");
            let (mut row, mut agent) = inbox_fixture_agent(
                &id,
                pane_num,
                "claude",
                handle,
                AgentStatus::Idle,
                false,
                now,
                AgentCard::default(),
            );
            pane_num += 1;
            row.worktree_path = Some(wt_path.display().to_string());
            row.checkout = Some(wt_path.display().to_string());
            row.worktree_branch = Some(format!("feat/{wt}"));
            row.channel = Some((*wt).to_owned());
            row.lane = Some(lane.clone());
            agent.worktree_path = Some(wt_path.display().to_string());
            agent.checkout = Some(wt_path.display().to_string());
            agent.channel = Some((*wt).to_owned());
            agent.lane = Some(lane.clone());
            rows.push(row);
            agents.push(agent);
        }
        let mut group = inbox_fixture_group(
            &format!("channel:{wt}"),
            wt,
            Some(&format!("feat/{wt}")),
            SidebarWorktreeKind::Worktree,
            false,
            rows,
        );
        group.place = Some(SidebarPlace {
            path: wt_path.clone(),
            foreign: false,
        });
        group.team = team.map(str::to_owned);
        if *landed {
            group.inactive = Some(SidebarInactive::Landed);
            group.landed = Some(true);
            group.pr_state = Some(WorktreePrState::Merged);
        }
        channels.insert(wt_path, (*wt).to_owned());
        groups.push(group);
    }

    let ws = WorkspaceId::from_project_root(&root);
    let mut snap = SidebarSnapshot::build_with_agents(ws, agents, now);
    snap.agent_panes = snap
        .agents
        .iter()
        .filter_map(|agent| {
            let pane_id = agent.pane.as_ref()?.pane_id.clone();
            Some(rimz::store::snapshot::PaneAgent {
                checkout: agent.lane_checkout().map(ToOwned::to_owned),
                root_lane: agent.in_trunk(),
                lane: agent.lane.clone(),
                kind: agent.kind.clone(),
                kind_ordinal: agent.kind_ordinal,
                name: agent.name.clone(),
                name_explicit: agent.name_explicit,
                profile: agent.profile.clone(),
                role: agent.role.clone(),
                channel: agent.channel.clone(),
                agent_id: Some(agent.agent_id.clone()),
                pane_id,
                pane_pid: None,
                worktree_path: agent.worktree_path.clone(),
                worktree_branch: agent.worktree_branch.clone(),
            })
        })
        .collect::<Vec<_>>()
        .into();
    snap.project_root = Some(root);
    snap.worktree_channels = channels;
    snap.worktree_groups = groups.into();
    snap
}

fn fixture_settings_values(
    rimz_style: bool,
) -> Vec<(&'static rimz::config::quick::QuickSetting, CurrentValue)> {
    QUICK_SETTINGS
        .iter()
        .map(|setting| {
            let value = if rimz_style && setting.key == "room.style" {
                CurrentValue::Set("rimz".to_owned())
            } else {
                CurrentValue::Unset
            };
            (setting, value)
        })
        .collect()
}

fn commands_state_m5(
    opener: Option<PaneId>,
    history: Vec<CommandUse>,
    keymap: RoomKeymap,
) -> PaletteState {
    let now = inbox_fixture_now();
    let snap = inbox_room_snapshot(now);
    let rimz_style = keymap.style.is_some();
    let mut state = PaletteState::new(Mode::Commands, opener, SESSION);
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    state.with_settings(fixture_settings_values(rimz_style));
    state.with_command_keymap(keymap);
    state.with_command_history(history);
    state
}

fn build_commands_target() -> PaletteState {
    let now = fixture_now();
    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), SESSION);
    state.refresh(room16(), true);
    state.tick_ages(now);
    state.with_command_keymap(fixture_commands_keymap());
    state.with_command_history(fixture_command_history(now));
    select_label(&mut state, "agents restart");
    state
}

fn build_commands_no_target() -> PaletteState {
    let now = fixture_now();
    let mut state = PaletteState::new(Mode::Commands, None, SESSION);
    state.refresh(room16(), true);
    state.tick_ages(now);
    state.with_command_keymap(fixture_commands_keymap());
    state.with_command_history(fixture_command_history(now));
    select_label(&mut state, "doctor");
    state
}

fn build_commands_filtered() -> PaletteState {
    let now = fixture_now();
    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), SESSION);
    state.refresh(room16(), true);
    state.tick_ages(now);
    state.with_command_keymap(fixture_commands_keymap());
    state.with_command_history(fixture_command_history(now));
    state.set_query(">st".to_owned());
    state
}

fn build_commands_act_failed() -> PaletteState {
    let now = fixture_now();
    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), SESSION);
    state.refresh(room16(), true);
    state.tick_ages(now);
    state.with_command_keymap(fixture_commands_keymap());
    select_label(&mut state, "agents compact");
    let args = vec![
        "agents".to_owned(),
        "compact".to_owned(),
        "@kind-cloud#main".to_owned(),
    ];
    state.begin_act(&args, "agents compact".to_owned());
    state.finish_act(ActOutcome::Failed {
        notice: format_act_failure_notice(
            "agents compact",
            Some(1),
            "error: agent pane did not accept compact",
        ),
    });
    state
}

fn build_commands_read_error() -> PaletteState {
    let now = fixture_now();
    let mut state = PaletteState::new(Mode::Commands, Some(pane(2)), SESSION);
    state.refresh(room16(), true);
    state.tick_ages(now);
    state.with_command_keymap(fixture_commands_keymap());
    select_label(&mut state, "sidebar walk next");
    state.set_read_error(
        "reading the room: snapshots/latest.json: unexpected end of file at line 1 column 4096"
            .to_owned(),
    );
    state
}

fn build_commands_catalog() -> PaletteState {
    let now = inbox_fixture_now();
    commands_state_m5(
        Some(pane(1)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    )
}

fn build_commands_fresh() -> PaletteState {
    commands_state_m5(None, Vec::new(), fixture_native_keymap())
}

fn build_commands_fit_failed() -> PaletteState {
    let now = inbox_fixture_now();
    commands_state_m5(
        Some(pane(3)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    )
}

fn build_commands_short_query() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "st");
    state
}

fn build_commands_danger_threshold() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "sto");
    state
}

fn build_commands_help_match() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "stopped");
    state
}

fn build_commands_no_match() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "zzqxy");
    state
}

fn build_commands_prefix_switch() -> PaletteState {
    let now = inbox_fixture_now();
    let keymap = fixture_commands_keymap();
    let mut state = commands_state_m5(Some(pane(2)), fixture_command_history(now), keymap.clone());
    state.with_keys_data(KeysData::new(keymap, SidebarKeymap::default(), Vec::new()));
    type_chars(&mut state, "?");
    assert_eq!(state.mode(), Mode::Keys);
    assert_eq!(state.query, "?");
    state
}

fn build_commands_argv_ok() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "worktree remove stage-file --force");
    state
}

fn build_commands_argv_pending() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "stats --window");
    state
}

fn build_commands_argv_error() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "worktree remove stage-file --forse");
    state
}

fn build_commands_form() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "stats --window week");
    state
}

fn build_commands_picker_enum() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "stats --window today");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_commands_picker_flags() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "stats --window week");
    for _ in 0..8 {
        press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
        if state
            .command_field()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::Flags))
        {
            break;
        }
    }
    assert!(
        state
            .command_field()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::Flags)),
        "commands.picker-flags must land on Flags picker"
    );
    for _ in 0..4 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    press_key(&mut state, KeyCode::Char(' '), KeyModifiers::NONE);
    state
}

fn fixture_worktree_verdicts() -> BTreeMap<String, WorktreeStateWord> {
    let specs = [
        ("add-comments", LandedVerdict::Landed),
        ("age-clock-hour", LandedVerdict::Landed),
        ("agent-transcript", LandedVerdict::Landed),
        ("agy-join", LandedVerdict::Landed),
        ("agy-limit-report", LandedVerdict::Landed),
        ("agy-rest", LandedVerdict::Unlanded),
        ("ask-checks", LandedVerdict::Unlanded),
        ("board-seats", LandedVerdict::Landed),
        ("cache-clocks", LandedVerdict::Landed),
        ("ci-test-archive", LandedVerdict::Landed),
        ("ci-testkit-split", LandedVerdict::Unlanded),
        ("stage-file", LandedVerdict::Unlanded),
    ];
    specs
        .into_iter()
        .map(|(name, landed)| {
            (
                name.to_owned(),
                WorktreeStateWord {
                    landed,
                    dirty: false,
                    external: false,
                },
            )
        })
        .collect()
}

fn build_commands_picker_worktree() -> PaletteState {
    let now = inbox_fixture_now();
    let snap = fixture_worktree_picker_snapshot(now);
    let mut state = PaletteState::new(Mode::Commands, None, SESSION);
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    state.with_settings(fixture_settings_values(false));
    state.with_command_keymap(fixture_commands_keymap());
    state.with_command_history(fixture_command_history(now));
    type_chars(&mut state, "worktree remove");
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    state.set_command_completer_state(CompleterLoadState::Ready(fixture_worktree_candidates()));
    state.set_worktree_verdicts(fixture_worktree_verdicts());
    state
}

fn worktree_merge_picker_fixture_state(with_verdicts: bool) -> PaletteState {
    let now = inbox_fixture_now();
    let root = PathBuf::from("/workspace/main");
    let group_specs: &[(&str, Option<&str>, &[&str])] = &[
        ("lane-closed", None, &["closed-solo"]),
        ("lane-cont", Some("forge"), &[]),
        ("lane-done", None, &["done-agent"]),
        ("lane-fail", None, &["fail-agent"]),
        ("probe", None, &["reviewer", "r1", "r2"]),
        ("rec-lane", None, &["scout", "s1", "s2"]),
    ];

    let mut groups = Vec::new();
    let mut agents = Vec::new();
    let mut channels = BTreeMap::new();
    let mut pane_num = 20u32;
    for (wt, team, holders) in group_specs {
        let wt_path = PathBuf::from(format!("/workspace/worktrees/{wt}"));
        let lane: Lane = serde_json::from_value(serde_json::json!({
            "home": "worktree",
            "path": wt_path.display().to_string(),
        }))
        .expect("fixture worktree lane");
        let mut rows = Vec::new();
        for (idx, handle) in holders.iter().enumerate() {
            let id = format!("merge-{wt}-{idx}");
            let (mut row, mut agent) = inbox_fixture_agent(
                &id,
                pane_num,
                "claude",
                handle,
                AgentStatus::Idle,
                false,
                now,
                AgentCard::default(),
            );
            pane_num += 1;
            row.worktree_path = Some(wt_path.display().to_string());
            row.checkout = Some(wt_path.display().to_string());
            row.worktree_branch = Some(format!("feat/{wt}"));
            row.channel = Some((*wt).to_owned());
            row.lane = Some(lane.clone());
            agent.worktree_path = Some(wt_path.display().to_string());
            agent.checkout = Some(wt_path.display().to_string());
            agent.channel = Some((*wt).to_owned());
            agent.lane = Some(lane.clone());
            rows.push(row);
            agents.push(agent);
        }
        let mut group = inbox_fixture_group(
            &format!("channel:{wt}"),
            wt,
            Some(&format!("feat/{wt}")),
            SidebarWorktreeKind::Worktree,
            false,
            rows,
        );
        group.place = Some(SidebarPlace {
            path: wt_path.clone(),
            foreign: false,
        });
        group.team = team.map(str::to_owned);
        channels.insert(wt_path, (*wt).to_owned());
        groups.push(group);
    }

    let ws = WorkspaceId::from_project_root(&root);
    let mut snap = SidebarSnapshot::build_with_agents(ws, agents, now);
    snap.agent_panes = snap
        .agents
        .iter()
        .filter_map(|agent| {
            let pane_id = agent.pane.as_ref()?.pane_id.clone();
            Some(rimz::store::snapshot::PaneAgent {
                checkout: agent.lane_checkout().map(ToOwned::to_owned),
                root_lane: agent.in_trunk(),
                lane: agent.lane.clone(),
                kind: agent.kind.clone(),
                kind_ordinal: agent.kind_ordinal,
                name: agent.name.clone(),
                name_explicit: agent.name_explicit,
                profile: agent.profile.clone(),
                role: agent.role.clone(),
                channel: agent.channel.clone(),
                agent_id: Some(agent.agent_id.clone()),
                pane_id,
                pane_pid: None,
                worktree_path: agent.worktree_path.clone(),
                worktree_branch: agent.worktree_branch.clone(),
            })
        })
        .collect::<Vec<_>>()
        .into();
    snap.project_root = Some(root);
    snap.worktree_channels = channels;
    snap.worktree_groups = groups.into();

    let mut candidates = vec![
        CompleteCandidate {
            value: "lane-closed".to_owned(),
            help: Some("feat/lane-closed".to_owned()),
            hidden: false,
        },
        CompleteCandidate {
            value: "lane-cont".to_owned(),
            help: Some("feat/lane-cont".to_owned()),
            hidden: false,
        },
        CompleteCandidate {
            value: "lane-done".to_owned(),
            help: Some("feat/lane-done".to_owned()),
            hidden: false,
        },
        CompleteCandidate {
            value: "lane-fail".to_owned(),
            help: Some("feat/lane-fail".to_owned()),
            hidden: false,
        },
        CompleteCandidate {
            value: "probe".to_owned(),
            help: Some("feat/probe".to_owned()),
            hidden: false,
        },
        CompleteCandidate {
            value: "rec-lane".to_owned(),
            help: Some("feat/rec-lane".to_owned()),
            hidden: false,
        },
    ];
    let mut verdicts = BTreeMap::new();
    let verdict = |landed, dirty| WorktreeStateWord {
        landed,
        dirty,
        external: false,
    };
    verdicts.insert(
        "lane-closed".to_owned(),
        verdict(LandedVerdict::Unlanded, false),
    );
    verdicts.insert(
        "lane-cont".to_owned(),
        verdict(LandedVerdict::Landed, false),
    );
    verdicts.insert(
        "lane-done".to_owned(),
        verdict(LandedVerdict::Landed, false),
    );
    verdicts.insert(
        "lane-fail".to_owned(),
        verdict(LandedVerdict::Landed, false),
    );
    verdicts.insert("probe".to_owned(), verdict(LandedVerdict::Landed, false));
    verdicts.insert("rec-lane".to_owned(), verdict(LandedVerdict::Landed, true));
    for idx in 1..=23 {
        let name = format!("scroll-{idx:02}");
        candidates.push(CompleteCandidate {
            value: name.clone(),
            help: Some(format!("feat/{name}")),
            hidden: false,
        });
        verdicts.insert(name, verdict(LandedVerdict::Landed, true));
    }

    let mut state = PaletteState::new(Mode::Commands, None, SESSION);
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    state.with_settings(fixture_settings_values(false));
    state.with_command_keymap(fixture_commands_keymap());
    state.with_command_history(fixture_command_history(now));
    type_chars(&mut state, "worktree merge");
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    state.set_command_completer_state(CompleterLoadState::Ready(candidates));
    if with_verdicts {
        state.set_worktree_verdicts(verdicts);
    }
    state
}

fn build_commands_worktree_picker_landed() -> PaletteState {
    worktree_merge_picker_fixture_state(true)
}

fn build_commands_worktree_picker_loading() -> PaletteState {
    worktree_merge_picker_fixture_state(false)
}

fn build_commands_picker_loading() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "loop logs");
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    state.set_command_completer_state(CompleterLoadState::Loading {
        started: Instant::now(),
        slow: true,
    });
    state
}

fn build_commands_picker_failed() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "loop logs");
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    state.set_command_completer_state(CompleterLoadState::Failed(
        "loop.toml: parse error at line 4".to_owned(),
    ));
    state
}

fn build_commands_picker_more() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "loop add");
    for _ in 0..16 {
        press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
        if state
            .command_field()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::MoreOptions))
        {
            break;
        }
    }
    assert!(
        state
            .command_field()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::MoreOptions)),
        "commands.picker-more must land on MoreOptions picker"
    );
    state
}

fn build_commands_required() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "worktree remove");
    state
}

fn build_commands_history_error() -> PaletteState {
    let mut state = commands_state_m5(Some(pane(2)), Vec::new(), fixture_commands_keymap());
    state.with_command_history_error(PathBuf::from(
        "/home/user/.rimz/command-history/commands.json",
    ));
    state
}

fn build_commands_forgot() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        None,
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    select_label(&mut state, "stats --window week");
    press_key(&mut state, KeyCode::Char('x'), KeyModifiers::CONTROL);
    state
}

fn build_commands_act_running() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(3)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    select_label(&mut state, "agents restart");
    let args = vec![
        "agents".to_owned(),
        "restart".to_owned(),
        "@witty-lens#main".to_owned(),
    ];
    state.begin_act(&args, "agents restart".to_owned());
    state.tick_act(Duration::from_secs(3), 0);
    state
}

fn fixture_worktree_list_lines() -> Vec<String> {
    vec![
        "103 worktrees in ~/workspace/rimio-ai/rimz-worktrees · 5 removable (rimz worktree sweep) · 89 in use · 8 with unlanded work".to_owned(),
        String::new(),
        "WORKTREE             BRANCH               PR  STATE             HOLDERS".to_owned(),
        "add-comments         add-comments         -   landed            @yagni#add-comments".to_owned(),
        "age-clock-hour       age-clock-hour       -   landed            @yagni#age-clock-hour".to_owned(),
        "agent-transcript     agent-transcript     -   landed            @triager#agent-transcript".to_owned(),
        "agy-join             agy-join             -   landed            team spot".to_owned(),
        "agy-limit-report     agy-limit-report     -   landed            team forge".to_owned(),
        "agy-rest             agy-rest             -   unlanded          -".to_owned(),
        "fix-checks           fix-checks           -   unlanded          @reviewer#fix-checks @coder#fix-checks +1 loop task shell-handy-lumen loop task team-forge-fix-checks-coder-ci-failed".to_owned(),
        "board-seats          board-seats          -   landed            @triager#board-seats".to_owned(),
        "cache-clocks         cache-clocks         -   landed            @yagni#cache-clocks".to_owned(),
        "ci-test-archive      ci-test-archive      -   landed            @coder#ci-test-archive @reviewer#ci-test-archive loop task team-spot-ci-test-archive-coder-ci-failed".to_owned(),
        "ci-testkit-split     ci-testkit-split     -   unlanded          @coder#ci-testkit-split @reviewer#ci-testkit-split loop task team-spot-ci-testkit-split-coder-ci-failed".to_owned(),
        "claude-account-home  claude-account-home  -   landed            @yagni#claude-account-home".to_owned(),
        "claude-compact-read  claude-compact-read  -   landed            @yagni#claude-compact-read".to_owned(),
        "claude-plan          claude-plan          -   landed            @yagni#claude-plan".to_owned(),
        "claude-retain        claude-retain        -   landed            @yagni#claude-retain".to_owned(),
        "close-flicker        close-flicker        -   landed            -".to_owned(),
        "closed-trim          closed-trim          -   unlanded          -".to_owned(),
        "compact-strand       compact-strand       -   landed            -".to_owned(),
        "config-comments      config-comments      -   landed            @yagni#config-comments".to_owned(),
        "engine-dedup         engine-dedup         -   unlanded          @coder#engine-dedup @scout#engine-dedup @reviewer#engine-dedup +1 loop task team-forge-engine-dedup-coder-ci-failed".to_owned(),
        "entry-lines          entry-lines          -   landed            @triager#entry-lines".to_owned(),
        "fast-close           fast-close           -   landed · dirty    @reviewer#fast-close @coder#fast-close".to_owned(),
        "figure-checks        figure-checks        -   unlanded          @coder#figure-checks @scout#figure-checks".to_owned(),
        "frozen-slow          frozen-slow          -   unlanded          @yagni#frozen-slow".to_owned(),
        "ghostty-escape       ghostty-escape       -   landed            team spot".to_owned(),
        "git-warm             git-warm             -   landed            @yagni#git-warm".to_owned(),
        "global-chords        global-chords        -   landed            -".to_owned(),
    ]
}

fn fixture_logs_stream_lines() -> Vec<String> {
    vec![
        "#main".to_owned(),
        String::new(),
        "rimz  → @level-kernel  12:36".to_owned(),
        "Your background agent settled:".to_owned(),
        "- @ux-palette-r2b: completed in 20m56s, task: \"palette UX round 2b (m2 final)\", response: /home/user/.rimz/ws/rimz-7552/out/level-kernel/ux-palette-r2b.output (~1.2k tokens, 36 lines)".to_owned(),
        "│".to_owned(),
        "│ @level-kernel  12:37".to_owned(),
        "│ Milestone 2 (the one-screen launch) is now building.".to_owned(),
        "│ When it lands, you'll be able to press Alt+n then".to_owned(),
        "│ pick a profile and worktree in one frame.".to_owned(),
        "│".to_owned(),
        "│ @coder  12:38".to_owned(),
        "│ Output view streaming and cancel ladder are wired.".to_owned(),
    ]
}

fn build_output_done() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "worktree list");
    state.open_output_view_from_commands(
        vec!["worktree".to_owned(), "list".to_owned()],
        true,
        false,
    );
    let view = state.output_view_mut().expect("output view");
    view.set_lines_for_test(fixture_worktree_list_lines(), 0);
    view.status = OutputStatus::Exited {
        code: Some(0),
        elapsed: Duration::from_millis(300),
    };
    state
}

fn build_output_nowrap() -> PaletteState {
    let mut state = build_output_done();
    press_key(&mut state, KeyCode::Char('w'), KeyModifiers::NONE);
    state
}

fn build_output_find() -> PaletteState {
    let mut state = build_output_done();
    press_key(&mut state, KeyCode::Char('/'), KeyModifiers::NONE);
    type_chars(&mut state, "engine");
    state
}

fn build_output_truncated() -> PaletteState {
    let mut state = build_output_done();
    let view = state.output_view_mut().expect("output view");
    view.set_lines_for_test(fixture_worktree_list_lines(), 1_204);
    view.status = OutputStatus::Exited {
        code: Some(0),
        elapsed: Duration::from_millis(1_200),
    };
    state
}

fn build_output_running() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "agents logs @level-kernel#main -n 40 -f");
    state.open_output_view_from_commands(
        vec![
            "agents".to_owned(),
            "logs".to_owned(),
            "@level-kernel#main".to_owned(),
            "-n".to_owned(),
            "40".to_owned(),
            "-f".to_owned(),
        ],
        true,
        true,
    );
    let view = state.output_view_mut().expect("output view");
    view.set_lines_for_test(fixture_logs_stream_lines(), 0);
    view.status = OutputStatus::Running {
        elapsed: Duration::from_secs(41),
        frame: 0,
    };
    state
}

fn build_output_scrolled() -> PaletteState {
    let mut state = build_output_running();
    let _ = render_state_buffer(&mut state, 60, 16, true);
    press_key(&mut state, KeyCode::Char('g'), KeyModifiers::NONE);
    state
}

fn build_output_failed() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "worktree remove stage-file");
    state.open_output_view_from_commands(
        vec![
            "worktree".to_owned(),
            "remove".to_owned(),
            "stage-file".to_owned(),
        ],
        true,
        false,
    );
    let view = state.output_view_mut().expect("output view");
    view.set_lines_for_test(
        vec![
            "error: worktree `stage-file` has uncommitted changes (2 files); commit or stash them, or pass --force".to_owned(),
        ],
        0,
    );
    view.status = OutputStatus::Exited {
        code: Some(1),
        elapsed: Duration::from_millis(200),
    };
    state
}

fn build_commands_output_canceled() -> PaletteState {
    let mut state = build_commands_catalog();
    state.handle_key(KeyCode::Down, KeyModifiers::NONE, 10);
    state.open_output_view_from_commands(
        vec![
            "agents".to_owned(),
            "logs".to_owned(),
            "@ux-palette-r4".to_owned(),
            "-n".to_owned(),
            "40".to_owned(),
        ],
        true,
        false,
    );
    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::CancelOutput
    );
    state.finish_output_view_run(rimz::proc::stream::EndKind::Canceled);
    state
}

fn build_output_start_failed() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "doctor");
    state.open_output_view_from_commands(vec!["doctor".to_owned()], true, false);
    state.fail_output_start("No such file or directory (os error 2)".to_owned());
    state
}

fn build_output_empty() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "worktree list");
    state.open_output_view_from_commands(
        vec!["worktree".to_owned(), "list".to_owned()],
        true,
        false,
    );
    let view = state.output_view_mut().expect("output view");
    view.status = OutputStatus::Exited {
        code: Some(0),
        elapsed: Duration::from_millis(100),
    };
    state
}

fn build_output_find_none() -> PaletteState {
    let mut state = build_output_done();
    press_key(&mut state, KeyCode::Char('/'), KeyModifiers::NONE);
    type_chars(&mut state, "zzqxy");
    state
}

fn finish_setting_picker_enter(state: &mut PaletteState, outcome: ActOutcome) {
    match state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10) {
        KeyOutcome::RunSettingWrite {
            setting,
            display_value,
            is_unset,
            ..
        } => {
            state.begin_setting_write(PendingSettingWrite {
                setting,
                display_value,
                is_unset,
            });
            state.finish_act(outcome);
        }
        other => panic!("expected RunSettingWrite on setting picker Enter, got {other:?}"),
    }
}

fn build_settings_theme_picker() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    state.open_setting_picker_for_test("theme.scheme");
    type_chars(&mut state, "catp");
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_settings_saved_live() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "theme");
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    type_chars(&mut state, "Catppuccin Mocha");
    finish_setting_picker_enter(&mut state, ActOutcome::Success);
    state
}

fn build_settings_saved_width() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "width");
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    type_chars(&mut state, "35");
    finish_setting_picker_enter(&mut state, ActOutcome::Success);
    state
}

fn build_settings_saved_reload() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "keym");
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    type_chars(&mut state, "vim");
    finish_setting_picker_enter(&mut state, ActOutcome::Success);
    state
}

fn build_settings_keymap_native() -> PaletteState {
    let mut state = commands_state_m5(None, Vec::new(), fixture_native_keymap());
    type_chars(&mut state, "keym");
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    type_chars(&mut state, "vim");
    finish_setting_picker_enter(&mut state, ActOutcome::Success);
    state
}

fn build_settings_not_in_effect() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    state.with_settings(
        QUICK_SETTINGS
            .iter()
            .map(|setting| {
                let value = match setting.key {
                    "theme.style" => CurrentValue::Invalid {
                        raw: "\"fancy\"".to_owned(),
                        reason: "unknown variant `fancy`, expected `default` or `modern`"
                            .to_owned(),
                    },
                    "theme.mode" => CurrentValue::NotInEffect {
                        value: "truecolor".to_owned(),
                        ignored: IgnoredFile {
                            file_name: "theme.toml",
                            reader: "the sidebar",
                            invalid_key: Some("style"),
                        },
                    },
                    _ => CurrentValue::Unset,
                };
                (setting, value)
            })
            .collect(),
    );
    type_chars(&mut state, "colour");
    state
}

fn build_settings_refused() -> PaletteState {
    let mut state = build_settings_theme_picker();
    finish_setting_picker_enter(
        &mut state,
        ActOutcome::Failed {
            notice: format_act_failure_notice(
                "config set theme.scheme",
                Some(1),
                "error: cannot set theme.scheme: the existing config is invalid\n",
            ),
        },
    );
    state
}

fn keys_state_m5(keymap: RoomKeymap) -> PaletteState {
    let rimz_style = keymap.style.is_some();
    let mut state = PaletteState::new(Mode::Keys, Some(pane(1)), SESSION);
    state.with_settings(fixture_settings_values(rimz_style));
    state.with_keys_data(KeysData::new(keymap, SidebarKeymap::default(), Vec::new()));
    state
}

fn build_keys_list() -> PaletteState {
    keys_state_m5(fixture_commands_keymap())
}

fn build_keys_search() -> PaletteState {
    let mut state = build_keys_list();
    type_chars(&mut state, "card");
    state
}

fn build_keys_no_match() -> PaletteState {
    let mut state = build_keys_list();
    type_chars(&mut state, "zzqxy");
    state
}

fn build_keys_native_style() -> PaletteState {
    keys_state_m5(fixture_native_keymap())
}

fn build_keys_ignored_binding() -> PaletteState {
    const TOML: &str = "\
[room]
style = \"rimz\"
[keys]
keymap = \"tmux\"
[keys.bind.normal]
\"Alt+u\" = { run = \"rimz pane send @coder#probe hi\" }
\"Alt+y\" = { run = \"rimz worktree list\" }
\"Alt+ü\" = \"palette.cards\"
[keys.bind.prefix]
\"q\" = \"bogus\"
";
    let machine = toml::from_str::<MachineConfig>(TOML).expect("static fixture ignored binding");
    let mut state = PaletteState::new(Mode::Keys, Some(pane(1)), SESSION);
    state.with_settings(fixture_settings_values_with_keymap(true, Some("tmux")));
    state.with_keys_data(KeysData::from_machine(&machine));
    state
}

fn build_keys_pending_reload() -> PaletteState {
    let mut state = build_keys_list();
    state.with_pending_reload(true);
    state
}

pub(super) fn keys_pending_reopened_before_record() -> (PaletteState, RoomKeysRecord) {
    let mut state = keys_state_m5(fixture_tmux_keymap());
    state.with_settings(fixture_settings_values_with_keymap(true, Some("tmux")));
    (
        state,
        fixture_room_keys_record(&fixture_clean_rimz_keymap()),
    )
}

fn build_keys_pending_reopened() -> PaletteState {
    let (mut state, record) = keys_pending_reopened_before_record();
    state.with_room_keys_record(Some(record));
    state
}

fn keys_pending_sent(ago: SignedDuration) -> PaletteState {
    let (mut state, record) = keys_pending_reopened_before_record();
    let sent_at = fixture_now()
        .checked_sub(ago)
        .expect("fixture timestamp arithmetic");
    state.tick_ages(fixture_now());
    state.with_room_keys_record(Some(RoomKeysRecord {
        sent_fingerprint: Some(fixture_tmux_keymap().fingerprint()),
        sent_at_ms: Some(
            u64::try_from(sent_at.as_millisecond()).expect("fixture stamp after the epoch"),
        ),
        ..record
    }));
    state
}

fn build_keys_pending_just_sent() -> PaletteState {
    keys_pending_sent(SignedDuration::from_secs(5))
}

fn build_keys_pending_not_taken() -> PaletteState {
    keys_pending_sent(SignedDuration::from_mins(2))
}

fn build_commands_pending_reopened() -> PaletteState {
    let applied = fixture_clean_rimz_keymap();
    let saved = fixture_tmux_keymap();
    let mut state = commands_state_m5(Some(pane(2)), Vec::new(), saved.clone());
    state.with_settings(fixture_settings_values_with_keymap(true, Some("tmux")));
    state.with_keys_data(KeysData::new(saved, SidebarKeymap::default(), Vec::new()));
    state.with_room_keys_record(Some(fixture_room_keys_record(&applied)));
    state
}

fn build_commands_keys_row_pending() -> PaletteState {
    let mut state = build_commands_pending_reopened();
    type_chars(&mut state, "keys");
    state
}

fn commands_pending_reload(saved: RoomKeymap) -> PaletteState {
    let mut state = commands_state_m5(Some(pane(2)), Vec::new(), saved.clone());
    state.with_settings(fixture_settings_values_with_keymap(true, Some("rimz")));
    state.with_keys_data(KeysData::new(saved, SidebarKeymap::default(), Vec::new()));
    state.with_room_keys_record(Some(fixture_room_keys_record(&fixture_tmux_keymap())));
    state
}

fn build_commands_pending_typed_form() -> PaletteState {
    let mut state = commands_pending_reload(fixture_clean_rimz_keymap());
    type_chars(&mut state, "sidebar walk next --worktree");
    state
}

fn build_commands_pending_target_row() -> PaletteState {
    const TOML: &str = "\
[room]
style = \"rimz\"
[keys]
keymap = \"rimz\"
[keys.bind.normal]
\"Alt+x\" = { run = \"rimz agents stop @level-kernel\" }
";
    let saved = toml::from_str::<MachineConfig>(TOML)
        .expect("static fixture stop binding")
        .room_keymap();
    let mut state = commands_pending_reload(saved);
    select_label(&mut state, "agents stop");
    state
}

fn build_keys_pending_reverted() -> PaletteState {
    let applied = fixture_clean_rimz_keymap();
    let mut state = keys_state_m5(applied.clone());
    state.with_room_keys_record(Some(fixture_room_keys_record(&applied)));
    state
}

fn build_keys_no_record() -> PaletteState {
    let saved = fixture_tmux_keymap();
    let mut state = keys_state_m5(saved);
    state.with_settings(fixture_settings_values_with_keymap(true, Some("tmux")));
    state.with_room_keys_record(None);
    state
}

fn build_keys_custom() -> PaletteState {
    const TOML: &str = "\
[room]
style = \"rimz\"
[keys]
keymap = \"rimz\"
[keys.bind.normal]
\"Alt+s\" = \"pane.split.down\"
\"Alt+v\" = \"pane.split.right\"
\"Alt+y\" = { run = \"rimz worktree list\" }
";
    let keymap = toml::from_str::<MachineConfig>(TOML)
        .expect("static fixture custom keymap")
        .room_keymap();
    let mut state = keys_state_m5(keymap);
    type_chars(&mut state, "worktree list");
    state
}

fn build_keys_custom_excluded() -> PaletteState {
    const TOML: &str = "\
[room]
style = \"rimz\"
[keys]
keymap = \"rimz\"
[keys.bind.normal]
\"Alt+s\" = \"pane.split.down\"
\"Alt+v\" = \"pane.split.right\"
\"Alt+y\" = { run = \"rimz message @coder 'ready for review'\" }
";
    let keymap = toml::from_str::<MachineConfig>(TOML)
        .expect("static fixture custom keymap")
        .room_keymap();
    let mut state = keys_state_m5(keymap);
    type_chars(&mut state, "message");
    state
}

fn build_keys_native_tool() -> PaletteState {
    let mut state = build_keys_list();
    type_chars(&mut state, "split");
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

fn build_new_draft_kept() -> PaletteState {
    let mut state = build_new_profiles().with_kept_draft_offer(PaletteDraft {
        query: "+brain --prompt 'keep this draft'".to_owned(),
        cursor: 33,
        selected_id: Some("profile:brainstormer".to_owned()),
        scroll: 0,
        seeded_room_checkout: false,
        target_name: Some("brainstormer".to_owned()),
        updated_at: u64::try_from(minutes_ago(2).as_millisecond()).unwrap_or(0),
    });
    state.tick_ages(fixture_now());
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
        seat: None,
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

fn ready_new_beside_probe_coder() -> PaletteState {
    let mut setup = places8(FoldedHistory::default());
    if let Some(trees) = setup.trees.as_mut() {
        trees.push(Tree {
            name: "probe".to_owned(),
            path: PathBuf::from("/workspace/worktrees/probe"),
            branch: "probe".to_owned(),
        });
    }
    let mut cards = room16();
    cards.push(agent_card(
        17,
        "@coder",
        "claude",
        "running",
        "probe the pane split",
        "probe",
        None,
        false,
    ));
    let mut state = PaletteState::new(Mode::New, Some(pane(17)), SESSION).with_launch(setup);
    state.refresh(cards, true);
    state
}

fn build_new_open_picker_pane() -> PaletteState {
    let mut state = ready_new_beside_probe_coder();
    type_chars(&mut state, "brainstormer");
    for _ in 0..4 {
        press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    }
    for _ in 0..2 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    state
}

fn build_new_open_picker_shell() -> PaletteState {
    let mut setup = places8(FoldedHistory::default());
    if let Some(trees) = setup.trees.as_mut() {
        trees.push(Tree {
            name: "probe".to_owned(),
            path: PathBuf::from("/workspace/worktrees/probe"),
            branch: "probe".to_owned(),
        });
    }
    let mut cards = room16();
    let checkout = PathBuf::from("/workspace/worktrees/probe");
    cards.push(Candidate {
        id: "proc-17".to_owned(),
        pane: Some(pane(17)),
        target: "tmux:%17".to_owned(),
        focus_target: None,
        agent: false,
        compact: false,
        label: "bash".to_owned(),
        name: String::new(),
        role: None,
        kind: String::new(),
        status: "idle".to_owned(),
        description: String::new(),
        row_description: String::new(),
        lane: None,
        worktree: "probe".to_owned(),
        branch: "probe".to_owned(),
        pr: None,
        group_key: "channel:probe".to_owned(),
        checkout: Some(checkout.clone()),
        place: CardPlace::Worktree {
            name: "probe".to_owned(),
            path: checkout,
        },
        cohort: None,
        team: None,
        status_head: status_head_from_str(false, "idle"),
        age_clock: RowAgeClock::None,
        unread: false,
        inbox_key: rest_inbox_key(17),
        ask_kind: None,
        ask_detail: None,
        extra_asks: 0,
        error_or_pause_reason: None,
        hibernating: false,
        model_display: None,
        effort: None,
        fast: false,
        last_activity: None,
        registered_at: None,
        context_percent: None,
        resumable: false,
        plan_ask_id: None,
    });
    let mut state = PaletteState::new(Mode::New, Some(pane(17)), SESSION).with_launch(setup);
    state.refresh(cards, true);
    type_chars(&mut state, "brainstormer");
    for _ in 0..4 {
        press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    }
    for _ in 0..2 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    state
}

fn build_new_picked_before_profile() -> PaletteState {
    let mut state = ready_new_beside_probe_coder();
    for _ in 0..3 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    for _ in 0..4 {
        press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    }
    for _ in 0..2 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    state
}

fn build_new_open_picker_no_opener() -> PaletteState {
    let mut state = ready_new_with_opener(None);
    type_chars(&mut state, "brainstormer");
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

fn seed_history_pinned_draft_differs() -> FoldedHistory {
    assert_isolated_test_home();
    let brain_sonnet = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        model: Some("sonnet".to_owned()),
        effort: Some("xhigh".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    launch_history::pin(&brain_sonnet).expect("pin brainstormer sonnet");
    record_many(&brain_sonnet, 0, 1, minutes_ago(3));

    let brain_opus_xhigh = CombinationKey::new(CombinationFields {
        profile: "brainstormer".to_owned(),
        effort: Some("xhigh".to_owned()),
        ..CombinationFields::default()
    })
    .unwrap();
    record_many(&brain_opus_xhigh, 1, 1, minutes_ago(1));

    let profiles = profiles39();
    let catalog = fixture_catalog();
    let view = launch_history::view(fixture_now(), |name| {
        profiles.iter().any(|profile| profile.name == name)
    })
    .expect("read seeded pinned-draft-differs history");
    FoldedHistory::from_view(view, &profiles, &catalog)
}

fn build_new_pinned_row_draft_differs() -> PaletteState {
    let mut state = ready_new_with(seed_history_pinned_draft_differs());
    type_chars(&mut state, "brainstormer --model neon");
    state
}

fn build_new_draft_pinned() -> PaletteState {
    let mut state = build_new_pinned_row_draft_differs();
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

const EXIT_SPLIT_STDERR: &str = "\
error: splitting the agent into a new pane
  no space for a new pane
  multiplexer command failed: /usr/local/bin/tmux split-window #{pane_id} ...: no space for a new pane
";

const EXIT_NAME_TAKEN_STDERR: &str = "\
warning: active session holds agent name `level-kernel`
  pane tmux:%2 in #root
error: agent name `level-kernel` is already in use
  pick another name with `-n <name>` or omit `-n` to generate one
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

fn build_new_launching_esc() -> PaletteState {
    let mut state = build_new_launching();
    assert_eq!(
        state.handle_key(KeyCode::Esc, KeyModifiers::NONE, 10),
        KeyOutcome::Continue
    );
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

fn build_new_launch_failed_split() -> PaletteState {
    let mut state = ready_new_beside_probe_coder();
    type_chars(&mut state, "brainstormer --new-pane");
    assert_eq!(
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10),
        KeyOutcome::Activate
    );
    let summary = state
        .current_launch_summary()
        .expect("launch-failed-split fixture summary");
    state.begin_launch(summary);
    state.finish_launch(LaunchChildOutcome::SplitFailed {
        exit_code: Some(1),
        stderr: EXIT_SPLIT_STDERR.to_owned(),
        host_failure: None,
    });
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

struct FixturePreviewEnv {
    _dir: tempfile::TempDir,
    project: PathBuf,
    config: MachineConfig,
    effective: rimz::config::effective::LaunchAgents,
    runtime: RuntimePaths,
    state_paths: StatePaths,
}

impl FixturePreviewEnv {
    fn new(
        brainstormer_mode: &str,
        declared_accounts: &[(&str, &str)],
        machine_use: &[(&str, &str)],
        room_pins: &[(&str, &str)],
        runtime_root_override: Option<&Path>,
    ) -> Self {
        assert_isolated_test_home();
        let rimz_home = PathBuf::from(std::env::var_os("RIMZ_HOME").expect("isolated RIMZ_HOME"));
        let agents_dir = rimz_home.join("agents");
        std::fs::create_dir_all(&agents_dir).expect("create isolated agents dir");

        let mut config_toml = String::from(
            "[tiers]\nrouting = \"fallback\"\nintern = [\"luna\", \"haiku\"]\njunior = [\"sol\", \"sonnet\"]\nsenior = [\"opus\", \"astra\"]\nprincipal = [\"fable\"]\n",
        );
        for &(kind, name) in declared_accounts {
            let home = rimz_home.join("accounts").join(format!("{kind}-{name}"));
            std::fs::create_dir_all(&home).expect("create fixture account home");
            config_toml.push_str(&format!(
                "\n[accounts.{kind}.{name}]\nhome = '{}'\n",
                home.display()
            ));
        }
        if !machine_use.is_empty() {
            config_toml.push_str("\n[accounts.use]\n");
            for &(kind, name) in machine_use {
                config_toml.push_str(&format!("{kind} = \"{name}\"\n"));
            }
        }
        std::fs::write(rimz_home.join("config.toml"), &config_toml)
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
        let config = MachineConfig::load().expect("load isolated fixture MachineConfig");

        let dir = tempfile::tempdir().expect("tempdir for fixture preview");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("create fixture project dir");
        let ws = WorkspaceId::from_project_root(&project);
        let runtime_root = runtime_root_override.unwrap_or_else(|| dir.path());
        let runtime = RuntimePaths::under(ws.clone(), runtime_root).expect("fixture runtime paths");
        let state_paths = StatePaths::under(ws.clone(), runtime_root).expect("fixture state paths");
        runtime.ensure_dirs().expect("ensure fixture runtime dirs");
        state_paths
            .ensure_dirs()
            .expect("ensure fixture state dirs");

        if !room_pins.is_empty() {
            let pins: BTreeMap<&str, &str> = room_pins.iter().copied().collect();
            let record_json = serde_json::json!({
                "layout": 2,
                "workspace_id": ws.as_str(),
                "project_root": project,
                "session_name": SESSION,
                "pins": pins,
                "updated_at": fixture_now().to_string(),
            });
            std::fs::write(
                &state_paths.workspace_record,
                serde_json::to_vec(&record_json).expect("encode workspace record"),
            )
            .expect("write workspace record");
        }

        let effective =
            rimz::config::effective::load(&config, &project).expect("fixture effective");
        Self {
            _dir: dir,
            project,
            config,
            effective,
            runtime,
            state_paths,
        }
    }

    fn write_accounts_cache(&self, entries: &[(&str, RecordedLogin, Option<Timestamp>)]) {
        let mut logins = BTreeMap::new();
        for &(key, login, checked_at) in entries {
            let parsed = key.parse::<LoginKey>().expect("fixture login key");
            let ms = checked_at.map_or(0, |ts| u64::try_from(ts.as_millisecond()).unwrap_or(0));
            logins.insert(
                parsed,
                ProviderRecord {
                    probed_at_ms: ms,
                    ok: true,
                    login: Some(login),
                    login_at_ms: checked_at.map(|_| ms),
                    ..Default::default()
                },
            );
        }
        rimz::disk::atomic::write_temp_then_rename_cache(
            &self.runtime.shared_accounts_path(),
            &AccountsCache { logins },
        )
        .expect("write fixture accounts cache");
    }

    fn write_failed_probe_accounts_cache(&self, entries: &[(&str, RecordedLogin, Timestamp)]) {
        let mut logins = BTreeMap::new();
        for &(key, login, checked_at) in entries {
            let parsed = key.parse::<LoginKey>().expect("fixture login key");
            let ms = u64::try_from(checked_at.as_millisecond()).unwrap_or(0);
            logins.insert(
                parsed,
                ProviderRecord {
                    probed_at_ms: ms,
                    ok: false,
                    consecutive_failures: 1,
                    probe_error: Some(AccountProbeError::SpawnFailed),
                    login: Some(login),
                    login_at_ms: Some(ms),
                    ..Default::default()
                },
            );
        }
        rimz::disk::atomic::write_temp_then_rename_cache(
            &self.runtime.shared_accounts_path(),
            &AccountsCache { logins },
        )
        .expect("write failed-probe fixture accounts cache");
    }

    fn write_corrupt_accounts_cache(&self) {
        std::fs::write(self.runtime.shared_accounts_path(), "{corrupt")
            .expect("write corrupt fixture accounts cache");
    }

    fn run_git(&self, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(&self.project)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
            .output()
            .expect("run git for fixture worktree");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_git_repo(&self) {
        self.run_git(&["init", "-q", "-b", "main"]);
        std::fs::write(self.project.join("README.md"), "fixture\n").expect("write fixture README");
        self.run_git(&["add", "README.md"]);
        self.run_git(&["commit", "-q", "-m", "init"]);
    }

    fn create_unmanaged_worktree(&self, name: &str) {
        self.init_git_repo();
        let unmanaged_path =
            rimz::worktree::worktree_path(&self.project, &self.config.agents.worktree, name)
                .expect("compute fixture unmanaged worktree path");
        std::fs::create_dir_all(unmanaged_path.parent().expect("worktree parent"))
            .expect("create fixture worktree parent");
        self.run_git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            name,
            unmanaged_path.to_str().expect("utf8 worktree path"),
        ]);
    }

    fn create_managed_worktree(&self, name: &str) {
        self.init_git_repo();
        rimz::worktree::create(
            &self.project,
            &self.config.agents.worktree,
            Some(name),
            None,
            None,
            false,
            rimz::worktree::LaunchBase::Configured,
        )
        .expect("create managed fixture worktree");
    }

    fn preview_outcome(&self, query: &str, now: Timestamp) -> PreviewOutcome {
        let DraftParse::Ready(draft) = LaunchDraft::parse(query) else {
            panic!("fixture preview query must parse: {query:?}");
        };
        let ctx = PreviewContext {
            snapshot: None,
            machine: &self.config,
            effective: &self.effective,
            room: Some((&self.runtime, &self.state_paths)),
            lane: None,
            cwd: &self.project,
            repo_root: Some(&self.project),
            now,
        };
        match draft.preview(&ctx) {
            Ok(preview) => PreviewOutcome::resolved(preview),
            Err(PreviewError::Refused(msg)) => PreviewOutcome::Refused(msg),
            Err(PreviewError::Failed { reason, detail }) => {
                PreviewOutcome::Failed { reason, detail }
            }
        }
    }

    fn add_forge_team(&mut self) -> Vec<Team> {
        let rimz_home = PathBuf::from(std::env::var_os("RIMZ_HOME").expect("isolated RIMZ_HOME"));
        let agents_dir = rimz_home.join("agents");
        let teams_dir = rimz_home.join("teams");
        std::fs::create_dir_all(&agents_dir).expect("create isolated agents dir");
        std::fs::create_dir_all(&teams_dir).expect("create isolated teams dir");
        std::fs::write(
            agents_dir.join("coder.md"),
            "---\ndescription: Coder fixture.\nharness: claude\nmodel: fable\neffort: high\nmode: auto\n---\nImplement the change.\n",
        )
        .expect("write coder.md");
        std::fs::write(
            agents_dir.join("scout.md"),
            "---\ndescription: Scout fixture.\nharness: claude\nmodel: opus\neffort: high\nmode: auto\n---\nExplore the codebase.\n",
        )
        .expect("write scout.md");
        std::fs::write(
            agents_dir.join("reviewer.md"),
            "---\ndescription: Reviewer fixture.\nharness: claude\nmodel: opus\neffort: high\nmode: auto\n---\nReview the diff.\n",
        )
        .expect("write reviewer.md");
        std::fs::write(
            teams_dir.join("forge.md"),
            "---\ndescription: Forge fixture team.\nlayout: 'coder/scout,reviewer'\nleader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: coder\n    owns: [Build]\n  - role: scout\n    profile: scout\n  - role: reviewer\n    profile: reviewer\n---\nForge team.\n",
        )
        .expect("write forge.md");
        let (config, sources) =
            MachineConfig::load_with_agent_spec_sources().expect("reload fixture config");
        let effective = rimz::config::effective::load(&config, &self.project)
            .expect("reload fixture effective");
        self.config = config;
        self.effective = effective;
        load_teams(&self.config, &sources, Some(&self.effective), fixture_now())
    }

    fn preview_team_seat_outcome(&self, query: &str, role: &str, now: Timestamp) -> PreviewOutcome {
        let TeamDraftParse::Ready(draft) = TeamDraft::parse(query) else {
            panic!("fixture team preview query must parse: {query:?}");
        };
        let ctx = PreviewContext {
            snapshot: None,
            machine: &self.config,
            effective: &self.effective,
            room: Some((&self.runtime, &self.state_paths)),
            lane: None,
            cwd: &self.project,
            repo_root: Some(&self.project),
            now,
        };
        match draft.preview_seat(role, &ctx) {
            Ok(preview) => PreviewOutcome::resolved(preview),
            Err(PreviewError::Refused(msg)) => PreviewOutcome::Refused(msg),
            Err(PreviewError::Failed { reason, detail }) => {
                PreviewOutcome::Failed { reason, detail }
            }
        }
    }

    fn classify_worktree(&self, name: &str) -> Option<rimz::worktree::WorktreeClass> {
        rimz::worktree::classify_named(&self.project, &self.config.agents.worktree, name).ok()
    }
}

fn run_fixture_worktree_classifications(state: &mut PaletteState, env: &FixturePreviewEnv) {
    for name in state.worktree_names_to_classify() {
        let class = env.classify_worktree(&name);
        state.apply_worktree_class(name, class);
    }
}

fn run_fixture_preview(state: &mut PaletteState, env: &FixturePreviewEnv) {
    let req = state
        .preview_request_needed()
        .expect("fixture state must produce a preview request");
    let now = state
        .launch_setup()
        .expect("fixture state must have launch setup")
        .now();
    let outcome = env.preview_outcome(&req.query, now);
    state.apply_preview_result(PreviewResult {
        key: req.key,
        seat: req.seat,
        outcome,
        resolved_at: Instant::now(),
    });
}

fn run_fixture_team_preview(state: &mut PaletteState, env: &FixturePreviewEnv) {
    let reqs = state.preview_requests_needed();
    assert!(
        !reqs.is_empty(),
        "fixture team state must produce per-seat preview requests"
    );
    let now = state
        .launch_setup()
        .expect("fixture state must have launch setup")
        .now();
    for req in reqs {
        let outcome = match req.seat.as_deref() {
            Some(role) => env.preview_team_seat_outcome(&req.query, role, now),
            None => env.preview_outcome(&req.query, now),
        };
        state.apply_preview_result(PreviewResult {
            key: req.key,
            seat: req.seat,
            outcome,
            resolved_at: Instant::now(),
        });
    }
}

fn build_preview_fresh_mode_warning() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain --model astra");
    let env = FixturePreviewEnv::new(
        "auto-approve",
        &[("codex", "rimio")],
        &[("codex", "rimio")],
        &[],
        None,
    );
    env.write_accounts_cache(&[("codex@rimio", RecordedLogin::LoggedIn, None)]);
    run_fixture_preview(&mut state, &env);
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
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "debug --tier junior");
    let env = FixturePreviewEnv::new(
        "auto",
        &[("codex", "rimio")],
        &[("codex", "rimio")],
        &[],
        None,
    );
    env.write_accounts_cache(&[("codex@rimio", RecordedLogin::LoggedIn, None)]);
    run_fixture_preview(&mut state, &env);
    state
}

pub(crate) fn build_preview_account_logged_out_at(now: Timestamp) -> PaletteState {
    let mut setup = places8(seed_history6());
    setup.now = Some(now);
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), SESSION).with_launch(setup);
    state.refresh(room16(), true);
    type_chars(&mut state, "brain --model astra --account default");
    let env = FixturePreviewEnv::new(
        "auto-approve",
        &[("codex", "rimio")],
        &[("codex", "rimio")],
        &[],
        None,
    );
    env.write_failed_probe_accounts_cache(&[(
        "codex@default",
        RecordedLogin::LoggedOut,
        minutes_ago(3),
    )]);
    run_fixture_preview(&mut state, &env);
    state
}

fn build_preview_account_logged_out() -> PaletteState {
    build_preview_account_logged_out_at(fixture_now())
}

fn build_preview_refused() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "debug --harness claude --model astra");
    let env = FixturePreviewEnv::new("auto", &[], &[], &[], None);
    run_fixture_preview(&mut state, &env);
    state
}

fn build_preview_error() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    let env = FixturePreviewEnv::new("auto", &[], &[], &[], Some(Path::new("run")));
    env.write_corrupt_accounts_cache();
    run_fixture_preview(&mut state, &env);
    state
}

fn build_preview_draft_not_ready() -> PaletteState {
    let mut state = build_new_recents();
    type_chars(&mut state, "brain --model");
    state
}

fn build_new_where_not_managed() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain -w old-spike");
    let env = FixturePreviewEnv::new(
        "auto",
        &[("claude", "hooloovoo")],
        &[],
        &[("claude", "hooloovoo")],
        None,
    );
    env.write_accounts_cache(&[("claude@hooloovoo", RecordedLogin::LoggedIn, None)]);
    env.create_unmanaged_worktree("old-spike");
    run_fixture_worktree_classifications(&mut state, &env);
    run_fixture_preview(&mut state, &env);
    state
}

fn build_new_where_not_managed_from_trunk() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain -w old-spike --from-trunk");
    let env = FixturePreviewEnv::new(
        "auto",
        &[("claude", "hooloovoo")],
        &[],
        &[("claude", "hooloovoo")],
        None,
    );
    env.write_accounts_cache(&[("claude@hooloovoo", RecordedLogin::LoggedIn, None)]);
    env.create_unmanaged_worktree("old-spike");
    run_fixture_worktree_classifications(&mut state, &env);
    run_fixture_preview(&mut state, &env);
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
    let _ = state.tick_revalidation(stale_now + Duration::from_millis(200));
    state
}

fn build_enter_new_warning() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    let env = FixturePreviewEnv::new(
        "auto",
        &[("claude", "hooloovoo")],
        &[],
        &[("claude", "hooloovoo")],
        None,
    );
    env.write_accounts_cache(&[("claude@hooloovoo", RecordedLogin::LoggedIn, None)]);
    run_fixture_preview(&mut state, &env);
    let stale_now = Instant::now() + Duration::from_secs(31);
    let RevalidationDecision::Check(reqs) = state.request_launch(stale_now) else {
        panic!("enter_new_warning fixture must trigger revalidation check");
    };
    let req = reqs
        .into_iter()
        .next()
        .expect("enter_new_warning must produce a preview request");
    env.write_accounts_cache(&[("claude@hooloovoo", RecordedLogin::LoggedOut, None)]);
    let now = state
        .launch_setup()
        .expect("enter_new_warning must have launch setup")
        .now();
    let outcome = state.apply_preview_result_checked(PreviewResult {
        key: req.key,
        seat: req.seat,
        outcome: env.preview_outcome(&req.query, now),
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
    state.set_plan_error_for_test(
        "cannot read accounts cache: permission denied".to_owned(),
        None,
    );
    state
}

struct FixtureSilentNotices;

impl Interaction for FixtureSilentNotices {
    fn cross_repo(&mut self, _: &ResolvedWorkspace) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn unmanaged_checkout(&mut self, _: &str, _: &Path) -> anyhow::Result<bool> {
        Ok(false)
    }

    fn notice(&mut self, _: LauncherNotice<'_>) -> anyhow::Result<()> {
        Ok(())
    }
}

fn replay_channel_ask(
    send: impl FnOnce(&mut ChannelInteraction<FixtureSilentNotices>) -> bool + Send + 'static,
) -> LaunchAsk {
    let (mut host, channel) = rimz::launcher::answer_channel::pair()
        .expect("answer_channel::pair for fixture ask replay");
    let worker = std::thread::spawn(move || {
        let mut interaction = ChannelInteraction::new(channel, FixtureSilentNotices);
        send(&mut interaction)
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let received = loop {
        match host.try_recv() {
            RecvStatus::Message(ChildMessage::Ask(ask)) => break ask,
            RecvStatus::Pending if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            other => panic!("unexpected fixture ask channel status: {other:?}"),
        }
    };
    drop(host);
    assert!(
        !worker.join().expect("fixture ask sender thread"),
        "dropping host must decline the fixture ask"
    );
    received
}

pub(super) fn replay_channel_refusal(refusal: LaunchRefusal) -> LaunchRefusal {
    let (mut host, mut channel) = rimz::launcher::answer_channel::pair()
        .expect("answer_channel::pair for fixture refusal replay");
    channel
        .send_refusal(&refusal)
        .expect("send fixture refusal");
    drop(channel);
    match host.try_recv() {
        RecvStatus::Message(ChildMessage::Refused(received)) => received,
        other => panic!("unexpected fixture refusal channel status: {other:?}"),
    }
}

fn begin_fixture_launch(state: &mut PaletteState) -> Vec<String> {
    let RevalidationDecision::Launch(pending) = state.request_launch(Instant::now()) else {
        panic!("fixture state must be ready to launch");
    };
    let args = pending
        .single_args()
        .expect("fixture launch must be single")
        .to_vec();
    state.begin_launch(pending.summary);
    args
}

fn build_ask_unmanaged() -> PaletteState {
    let mut state = build_new_where_not_managed();
    let args = begin_fixture_launch(&mut state);
    let ask = replay_channel_ask(|interaction| {
        rimz::utils::env::with_frame(
            BTreeMap::from([("HOME".to_owned(), "/workspace".to_owned())]),
            PathBuf::from("/workspace/rimz"),
            || {
                interaction
                    .unmanaged_checkout(
                        "old-spike",
                        Path::new("/workspace/rimz/../rimz-worktrees/old-spike"),
                    )
                    .expect("unmanaged checkout ask")
            },
        )
    });
    state.open_launch_ask(ask, &args);
    state
}

fn build_ask_cross_repo() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain -w docs-pass");
    let env = FixturePreviewEnv::new(
        "auto",
        &[("claude", "hooloovoo")],
        &[],
        &[("claude", "hooloovoo")],
        None,
    );
    env.write_accounts_cache(&[("claude@hooloovoo", RecordedLogin::LoggedIn, None)]);
    run_fixture_preview(&mut state, &env);
    let args = begin_fixture_launch(&mut state);
    let ask = replay_channel_ask(|interaction| {
        let project_root = PathBuf::from("/workspace/rimz");
        let git_root = PathBuf::from("/workspace/rimz-docs");
        let workspace = ResolvedWorkspace {
            workspace_id: WorkspaceId::from_project_root(&project_root),
            session_name: SESSION.to_owned(),
            project_root,
            worktree_root: git_root.clone(),
            cwd_project_root: Some(git_root),
            root_class: RootClass::Repo,
            worktree_branch: Some("main".to_owned()),
            mux_hint: None,
        };
        interaction.cross_repo(&workspace).expect("cross-repo ask")
    });
    state.open_launch_ask(ask, &args);
    state
}

fn build_refused_work_in_progress() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain -w stage-file");
    let env = FixturePreviewEnv::new(
        "auto",
        &[("claude", "hooloovoo")],
        &[],
        &[("claude", "hooloovoo")],
        None,
    );
    env.write_accounts_cache(&[("claude@hooloovoo", RecordedLogin::LoggedIn, None)]);
    env.create_managed_worktree("stage-file");
    run_fixture_preview(&mut state, &env);
    begin_fixture_launch(&mut state);
    let refusal = replay_channel_refusal(LaunchRefusal::WorkInProgress {
        name: "stage-file".to_owned(),
        facts: vec![
            "worktree `stage-file`: created 7d ago".to_owned(),
            "last agent activity: 7d ago".to_owned(),
            "2 uncommitted files; not landed (3 commits ahead of main)".to_owned(),
        ],
        existing: vec![
            "rimz".to_owned(),
            "agents".to_owned(),
            "launch".to_owned(),
            "brainstormer".to_owned(),
            "-w".to_owned(),
            "stage-file".to_owned(),
            "--existing".to_owned(),
        ],
        resume: None,
    });
    state.finish_launch(LaunchChildOutcome::from_exit_with_refusal(
        Some(1),
        String::new(),
        Some(refusal),
    ));
    state
}

fn build_refused_work_in_progress_retry_selected() -> PaletteState {
    let mut state = build_refused_work_in_progress();
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_refused_work_in_progress_resume() -> PaletteState {
    let (mut state, env) = build_forge_team_state(false);
    env.create_managed_worktree("stage-file");
    type_chars(&mut state, "forge -w stage-file");
    run_fixture_team_preview(&mut state, &env);
    begin_fixture_launch(&mut state);
    let refusal = replay_channel_refusal(LaunchRefusal::WorkInProgress {
        name: "stage-file".to_owned(),
        facts: vec![
            "worktree `stage-file`: created 7d ago".to_owned(),
            "last agent activity: 7d ago".to_owned(),
            "2 uncommitted files; not landed (3 commits ahead of main)".to_owned(),
        ],
        existing: vec![
            "rimz".to_owned(),
            "teams".to_owned(),
            "launch".to_owned(),
            "forge".to_owned(),
            "-w".to_owned(),
            "stage-file".to_owned(),
            "--existing".to_owned(),
        ],
        resume: Some(vec![
            "rimz".to_owned(),
            "teams".to_owned(),
            "resume".to_owned(),
            "forge#stage-file".to_owned(),
        ]),
    });
    state.finish_launch(LaunchChildOutcome::from_exit_with_refusal(
        Some(1),
        String::new(),
        Some(refusal),
    ));
    state
}

fn build_refused_work_in_progress_resume_retry_selected() -> PaletteState {
    let mut state = build_refused_work_in_progress_resume();
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_answered_no() -> PaletteState {
    let mut state = build_ask_unmanaged();
    assert_eq!(
        state.handle_key(KeyCode::Char('n'), KeyModifiers::NONE, 10),
        KeyOutcome::AnswerLaunch(false)
    );
    state.finish_launch(LaunchChildOutcome::Declined);
    state
}

fn build_editor_preview_base(
    prompt_history: Vec<rimz::prompt_history::PromptEntry>,
) -> PaletteState {
    let mut setup = places8(seed_history6());
    setup.prompt_history = prompt_history;
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), SESSION).with_launch(setup);
    state.refresh(room16(), true);
    type_chars(&mut state, "brain --model astra");
    let env = FixturePreviewEnv::new(
        "auto-approve",
        &[("codex", "rimio")],
        &[("codex", "rimio")],
        &[],
        None,
    );
    env.write_accounts_cache(&[("codex@rimio", RecordedLogin::LoggedIn, None)]);
    run_fixture_preview(&mut state, &env);
    state
}

fn run_fixture_fake_editor(
    initial: &str,
    script_body: &str,
) -> Result<rimz::tui::editor::EditOutcome, rimz::tui::editor::EditorErr> {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("tempdir for fixture fake editor");
    let cwd = tmp.path().join("room");
    std::fs::create_dir_all(&cwd).expect("create fixture editor cwd");
    let workspace_id = WorkspaceId::from_project_root(&cwd);
    let runtime = RuntimePaths::under(workspace_id, tmp.path()).expect("fixture runtime paths");
    let script = tmp.path().join("nvim");
    std::fs::write(&script, format!("#!/bin/sh\n{script_body}\n")).expect("write fake nvim");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        .expect("chmod fake nvim");
    rimz::utils::env::with_frame(
        BTreeMap::from([("VISUAL".to_owned(), script.display().to_string())]),
        cwd.clone(),
        || rimz::tui::editor::edit_text(initial, &cwd, &runtime),
    )
}

const THREE_PARAGRAPH_PROMPT: &str = "\
Read the handoff at ~/.rimz/notes/handoff/20261209/palette-overhaul.md, then design m3: resolution preview, prompt editor, teams and in-palette worktree questions.

Write it to ux/round3.md and keep every mock at 100x30 and 60x16.";

fn build_editor_empty() -> PaletteState {
    assert_isolated_test_home();
    for idx in (1..=23).rev() {
        rimz::prompt_history::record(
            &format!("Earlier prompt {idx}"),
            "coder",
            hours_ago(idx + 1),
        )
        .expect("seed prompt history for editor_empty");
    }
    let entries = rimz::prompt_history::load().expect("load prompt history for editor_empty");
    assert_eq!(entries.len(), 23);
    let mut state = build_editor_preview_base(entries);
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    state
}

fn build_editor_three_paragraphs() -> PaletteState {
    let mut state = build_editor_preview_base(Vec::new());
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    state.handle_paste(THREE_PARAGRAPH_PROMPT);
    state
}

fn build_editor_history_list() -> PaletteState {
    assert_isolated_test_home();
    rimz::prompt_history::record(
        "Pick up the handoff for the stage-file worktree refusal and verify the retry row.",
        "forge",
        hours_ago(144),
    )
    .expect("seed oldest history entry");
    rimz::prompt_history::record(
        "Read the handoff report at /home/example/notes/round3.md and check every 60x16 frame.",
        "ux",
        hours_ago(24),
    )
    .expect("seed middle history entry");
    rimz::prompt_history::record(
        "Read the handoff at ~/.rimz/notes/handoff/20261209/engine-dedup.md and take the plan from section 3.\nGate before you hand off.\n\nReport the PR number.",
        "coder",
        hours_ago(2),
    )
    .expect("seed newest history entry");
    let entries = rimz::prompt_history::load().expect("load prompt history for history list");
    assert_eq!(entries.len(), 3);
    let mut state = build_editor_preview_base(entries);
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    press_key(&mut state, KeyCode::Char('r'), KeyModifiers::CONTROL);
    type_chars(&mut state, "hand");
    state
}

fn build_editor_paste_into_query() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    let env = FixturePreviewEnv::new(
        "auto",
        &[("claude", "hooloovoo")],
        &[],
        &[("claude", "hooloovoo")],
        None,
    );
    env.write_accounts_cache(&[("claude@hooloovoo", RecordedLogin::LoggedIn, None)]);
    run_fixture_preview(&mut state, &env);
    state.handle_paste(
        "Fix the flaky test in cli::hooks::lifecycle::context.\nIt fails about one run in twenty with a broken pipe:\n\nthread panicked at probes.rs:212:\n  called `Result::unwrap()` on an `Err` value: Os {\n    code: 32, kind: BrokenPipe, message: \"Broken pipe\"\n}\n\nFind the cause first; do not retry around it.",
    );
    state
}

fn build_editor_back_from_external() -> PaletteState {
    let mut state = build_editor_preview_base(Vec::new());
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    let initial = state.prompt_editor_text().unwrap_or_default();
    let outcome = run_fixture_fake_editor(
        &initial,
        "cat <<'EOF' > \"$1\"\nRead the handoff at ~/.rimz/notes/handoff/20261209/palette-overhaul.md, then design m3: resolution preview, prompt editor, teams and in-palette worktree questions.\n\nWrite it to ux/round3.md and keep every mock at 100x30 and 60x16.\n\nCheck every state against the m2 frames first.\nEOF",
    );
    state.apply_external_editor_outcome(outcome);
    state
}

fn build_editor_external_failed() -> PaletteState {
    let mut state = build_editor_three_paragraphs();
    let initial = state.prompt_editor_text().unwrap_or_default();
    let outcome = run_fixture_fake_editor(&initial, "exit 1");
    state.apply_external_editor_outcome(outcome);
    state
}

fn build_editor_over_cap() -> PaletteState {
    let mut state = build_editor_preview_base(Vec::new());
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    let mut lines = Vec::with_capacity(1600);
    for idx in 1..=1600 {
        let mut line =
            format!("Review palette module section {idx:04} and verify every boundary condition.");
        while line.len() < 79 {
            line.push('.');
        }
        lines.push(line);
    }
    let mut huge = lines.join("\n");
    huge.push('.');
    assert_eq!(huge.len(), 125 * 1024);
    state.handle_paste(&huge);
    state
}

fn write_fixture_forge_team() {
    assert_isolated_test_home();
    let home = rimz::disk::paths::rimz_home();
    std::fs::create_dir_all(home.join("agents")).expect("create fixture agents dir");
    std::fs::create_dir_all(home.join("teams")).expect("create fixture teams dir");
    std::fs::write(
        home.join("agents/dev.md"),
        "---\ndescription: Dev fixture.\nharness: claude\n---\nDev.\n",
    )
    .expect("write fixture dev agent");
    std::fs::write(
        home.join("teams/forge.md"),
        "---\ndescription: Forge fixture team.\nlayout: 'coder/scout,reviewer'\nleader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: dev\n    owns: [Build]\n  - role: scout\n    profile: dev\n  - role: reviewer\n    profile: dev\n---\nForge team.\n",
    )
    .expect("write fixture forge team");
}

fn fixture_snapshot_agent(
    id: &str,
    name: &str,
    path: &Path,
    lane: &Lane,
    team: Option<&str>,
    role: Option<&str>,
    pane_num: u32,
) -> (AgentState, SidebarRow) {
    let mut agent = rimz::testkit::agent_state("claude", id, fixture_now());
    agent.name = Some(name.to_owned());
    agent.worktree_path = Some(path.display().to_string());
    agent.checkout = Some(path.display().to_string());
    agent.lane = Some(lane.clone());
    agent.team = team.map(str::to_owned);
    agent.role = role.map(str::to_owned);
    agent.pane = Some(
        serde_json::from_value(serde_json::json!({
            "pane_id": pane(pane_num),
            "session_name": SESSION
        }))
        .expect("fixture pane handle"),
    );

    let row = SidebarRow {
        id: id.to_owned(),
        name: "claude".to_owned(),
        pane: agent.pane.clone(),
        worktree_path: Some(path.display().to_string()),
        checkout: Some(path.display().to_string()),
        worktree_branch: Some(
            lane.pin_name()
                .map_or_else(|| "main".to_owned(), |name| name.as_str().to_owned()),
        ),
        channel: lane.pin_name().map(|name| name.as_str().to_owned()),
        lane: Some(lane.clone()),
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: fixture_now(),
        card: RowCard::Agent(
            AgentCard {
                handle: Some(name.to_owned()),
                description: Some("palette launch confidence".to_owned()),
                status: AgentStatus::Running,
                team: team.map(str::to_owned),
                ..Default::default()
            }
            .into(),
        ),
    };
    (agent, row)
}

fn fixture_actions_group(
    key: &str,
    label: &str,
    kind: &str,
    place: &Path,
    team: Option<&str>,
    root_lane: bool,
    rows: Vec<SidebarRow>,
) -> SidebarWorktreeGroup {
    serde_json::from_value(serde_json::json!({
        "key": key,
        "label": label,
        "kind": kind,
        "place": { "path": place, "foreign": false },
        "team": team,
        "root_lane": root_lane,
        "rows": rows,
        "status_counts": [],
    }))
    .expect("fixture worktree group")
}

fn build_forge_worktree_snapshot(live_roles: &[&str]) -> SidebarSnapshot {
    let root = PathBuf::from("/workspace/main");
    let wt = PathBuf::from("/workspace/worktrees/palette-seams");
    let lane: Lane = serde_json::from_value(serde_json::json!({
        "home": "worktree",
        "path": wt.display().to_string(),
    }))
    .expect("fixture worktree lane");
    let all_specs = [
        ("coder-1", "coder", 1u32),
        ("scout-1", "scout", 2u32),
        ("reviewer-1", "reviewer", 3u32),
    ];
    let mut agents = Vec::new();
    let mut rows = Vec::new();
    for (id, role, pane_num) in all_specs {
        if !live_roles.contains(&role) {
            continue;
        }
        let (agent, row) =
            fixture_snapshot_agent(id, role, &wt, &lane, Some("forge"), Some(role), pane_num);
        agents.push(agent);
        rows.push(row);
    }
    let mut snap = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(&root),
        agents,
        fixture_now(),
    )
    .with_project_root(Some(root.clone()))
    .with_worktree_roots(
        vec![root, wt.clone()],
        BTreeMap::from([(wt.clone(), "palette-seams".to_owned())]),
    );
    snap.worktree_groups = vec![fixture_actions_group(
        "channel:palette-seams",
        "palette-seams",
        "channel",
        &wt,
        Some("forge"),
        false,
        rows,
    )]
    .into();
    snap
}

fn load_actions_seats(state: &mut PaletteState) {
    let project = tempfile::tempdir().expect("tempdir for fixture actions project");
    if let Some(team) = state.pending_team_seat_load().map(str::to_owned) {
        let outcome = load_team_seats(project.path(), &team);
        assert!(
            state.apply_team_seat_load(&team, outcome),
            "fixture actions seat load must apply for {team}"
        );
    }
}

fn build_actions_new_here() -> PaletteState {
    write_fixture_forge_team();
    let snap = build_forge_worktree_snapshot(&["coder"]);
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), fixture_now()),
        true,
        fixture_now(),
    );
    select_label(&mut state, "@coder");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    load_actions_seats(&mut state);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_actions_continue() -> PaletteState {
    let mut state = build_actions_new_here();
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_actions_continue_fresh() -> PaletteState {
    let mut state = build_actions_continue();
    let KeyOutcome::ResumeLaunch(pending) =
        state.handle_key(KeyCode::Enter, KeyModifiers::NONE, 10)
    else {
        panic!("actions_continue_fresh must invoke Continue");
    };
    state.begin_launch(pending.summary);
    let published = build_forge_worktree_snapshot(&["coder", "scout", "reviewer"]);
    state.refresh_room_at(
        room_roster_with_root_at(&published, published.project_root.as_deref(), fixture_now()),
        true,
        fixture_now(),
    );
    state.finish_launch(LaunchChildOutcome::ContinueOutcome(Box::new(
        ContinueReport {
            kind: ContinueRunKind::Continue,
            team: "forge".to_owned(),
            lane: "palette-seams".to_owned(),
            opener_label: "@coder".to_owned(),
            seats: vec![
                ContinueSeatOutcome {
                    seat: "forge.scout".to_owned(),
                    focus_target: ContinueFocusTarget::team_seat("forge", "scout", "palette-seams"),
                    kind: SeatOutcomeKind::StartedFresh {
                        reason: ContinueReason::from_fresh_receipt(),
                    },
                },
                ContinueSeatOutcome {
                    seat: "forge.reviewer".to_owned(),
                    focus_target: ContinueFocusTarget::team_seat(
                        "forge",
                        "reviewer",
                        "palette-seams",
                    ),
                    kind: SeatOutcomeKind::StartedFresh {
                        reason: classify_continue_reason(
                            "nothing to resume for `forge.reviewer` in worktree `palette-seams`; launch without `--continue` to start a new session",
                        ),
                    },
                },
                ContinueSeatOutcome::was_live("forge", "coder", "palette-seams"),
            ],
            stop: ContinueStopKind::Completed,
        },
    )));
    state
}

fn build_actions_all_live_muted() -> PaletteState {
    write_fixture_forge_team();
    let snap = build_forge_worktree_snapshot(&["coder", "scout", "reviewer"]);
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), fixture_now()),
        true,
        fixture_now(),
    );
    select_label(&mut state, "@coder");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    load_actions_seats(&mut state);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    state
}

fn build_actions_lane_not_worktree() -> PaletteState {
    write_fixture_forge_team();
    let root = PathBuf::from("/workspace/main");
    let lane: Lane = serde_json::from_value(serde_json::json!({
        "home": "trunk",
        "path": root.display().to_string(),
        "name": "forge",
    }))
    .expect("fixture trunk team lane");
    let (coder, coder_row) = fixture_snapshot_agent(
        "trunk-coder",
        "coder",
        &root,
        &lane,
        Some("forge"),
        Some("coder"),
        1,
    );
    let (scout, scout_row) = fixture_snapshot_agent(
        "trunk-scout",
        "scout",
        &root,
        &lane,
        Some("forge"),
        Some("scout"),
        2,
    );
    let mut snap = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(&root),
        vec![coder, scout],
        fixture_now(),
    )
    .with_project_root(Some(root.clone()))
    .with_worktree_roots(vec![root.clone()], BTreeMap::new());
    snap.worktree_groups = vec![fixture_actions_group(
        "channel:forge",
        "forge",
        "channel",
        &root,
        Some("forge"),
        false,
        vec![coder_row, scout_row],
    )]
    .into();
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION);
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), fixture_now()),
        true,
        fixture_now(),
    );
    select_label(&mut state, "@coder");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    load_actions_seats(&mut state);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    state
}

fn build_actions_show() -> PaletteState {
    let mut state = build_agents_inbox();
    select_label(&mut state, "@witty-lens");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    for _ in 0..2 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    state
}

fn build_actions_restart() -> PaletteState {
    let mut state = build_agents_inbox();
    select_label(&mut state, "@witty-lens");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    for _ in 0..5 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    state
}

fn build_actions_stop() -> PaletteState {
    let mut state = build_actions_restart();
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_actions_stop_not_resumable() -> PaletteState {
    let now = fixture_now();
    let root = PathBuf::from("/workspace/main");
    let trunk_lane: Lane = serde_json::from_value(serde_json::json!({
        "home": "trunk",
        "path": root.display().to_string(),
    }))
    .expect("fixture trunk lane");
    let (mut warm_row, mut warm_agent) = inbox_fixture_agent(
        "launch_warm-camp",
        11,
        "amp",
        "warm-camp",
        AgentStatus::Idle,
        false,
        inbox_mins_ago(now, 20),
        AgentCard::default(),
    );
    warm_row.worktree_branch = Some("main".to_owned());
    warm_row.lane = Some(trunk_lane.clone());
    warm_agent.lane = Some(trunk_lane);
    warm_agent.worktree_path = Some(root.display().to_string());
    let mut g_main = inbox_fixture_group(
        "root",
        "main",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![warm_row],
    );
    g_main.place = Some(SidebarPlace {
        path: root.clone(),
        foreign: false,
    });
    let mut snap = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(&root),
        vec![warm_agent],
        now,
    )
    .with_project_root(Some(root.clone()))
    .with_worktree_roots(vec![root], BTreeMap::new());
    snap.worktree_groups = vec![g_main].into();
    let mut state = PaletteState::new(Mode::Cards, None, SESSION);
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    for _ in 0..5 {
        press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    }
    state
}

fn build_actions_closed_seat() -> PaletteState {
    write_fixture_forge_team();
    let mut state = build_agents_closed_seat();
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    load_actions_seats(&mut state);
    state
}

fn build_actions_process() -> PaletteState {
    let mut state = build_agents_inbox();
    select_label(&mut state, "sh");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    state
}

fn build_actions_rowless() -> PaletteState {
    let mut state = build_agents_rowless();
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    state
}

fn build_new_seeded_from_card() -> PaletteState {
    let mut setup = places8(seed_history6());
    if let Some(trees) = setup.trees.as_mut() {
        trees.push(Tree {
            name: "palette-seams".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-seams"),
            branch: "palette-seams".to_owned(),
        });
    }
    let snap = build_forge_worktree_snapshot(&["coder"]);
    let mut state = PaletteState::new(Mode::Cards, Some(pane(1)), SESSION).with_launch(setup);
    state.refresh(candidates(&snap), true);
    select_label(&mut state, "@coder");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Enter, KeyModifiers::NONE);
    state
}

fn build_forge_live_lanes_snapshot() -> SidebarSnapshot {
    let root = PathBuf::from("/workspace/main");
    let root_lane: Lane = serde_json::from_value(serde_json::json!({
        "home": "trunk",
        "path": root.display().to_string(),
    }))
    .expect("fixture trunk lane");
    let (opener, opener_row) =
        fixture_snapshot_agent("root-1", "level-kernel", &root, &root_lane, None, None, 1);

    let mut agents = vec![opener];
    let mut groups = vec![fixture_actions_group(
        "root",
        "root",
        "worktree",
        &root,
        None,
        true,
        vec![opener_row],
    )];
    let mut worktree_roots = vec![root.clone()];
    let mut worktree_names = BTreeMap::new();

    for (idx, (lane_name, roles)) in [
        ("palette-seams", &["coder", "scout", "reviewer"][..]),
        ("palette-launch", &["coder", "scout"][..]),
        ("engine-dedup", &["coder"][..]),
        ("ask-checks", &["coder", "scout", "reviewer"][..]),
        ("figure-checks", &["coder", "scout", "reviewer"][..]),
    ]
    .into_iter()
    .enumerate()
    {
        let wt = PathBuf::from(format!("/workspace/worktrees/{lane_name}"));
        let lane: Lane = serde_json::from_value(serde_json::json!({
            "home": "worktree",
            "path": wt.display().to_string(),
        }))
        .expect("fixture forge worktree lane");
        let mut group_rows = Vec::new();
        for (role_idx, role) in roles.iter().enumerate() {
            let (agent, row) = fixture_snapshot_agent(
                &format!("forge-{role}-{idx}"),
                role,
                &wt,
                &lane,
                Some("forge"),
                Some(role),
                10 + (idx * 3 + role_idx) as u32,
            );
            agents.push(agent);
            group_rows.push(row);
        }
        worktree_roots.push(wt.clone());
        worktree_names.insert(wt.clone(), lane_name.to_owned());
        groups.push(fixture_actions_group(
            &format!("channel:{lane_name}"),
            lane_name,
            "channel",
            &wt,
            Some("forge"),
            false,
            group_rows,
        ));
    }

    let mut snap = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(&root),
        agents,
        fixture_now(),
    )
    .with_project_root(Some(root))
    .with_worktree_roots(worktree_roots, worktree_names);
    snap.worktree_groups = groups.into();
    snap
}

fn build_forge_team_state(many_trees: bool) -> (PaletteState, FixturePreviewEnv) {
    let mut env = FixturePreviewEnv::new(
        "auto",
        &[("claude", "hooloovoo")],
        &[],
        &[("claude", "hooloovoo")],
        None,
    );
    env.write_accounts_cache(&[("claude@hooloovoo", RecordedLogin::LoggedIn, None)]);
    let teams = env.add_forge_team();
    let mut setup = if many_trees {
        places104(seed_history6())
    } else {
        places8(seed_history6())
    };
    setup.teams = teams;
    if let Some(trees) = setup.trees.as_mut() {
        for name in [
            "palette-seams",
            "palette-launch",
            "engine-dedup",
            "ask-checks",
            "figure-checks",
            "accounts-flake",
            "adapter-model",
            "age-clock-glyph",
            "agents-root",
        ] {
            if !trees.iter().any(|tree| tree.name == name) {
                trees.push(Tree {
                    name: name.to_owned(),
                    path: PathBuf::from(format!("/workspace/worktrees/{name}")),
                    branch: name.to_owned(),
                });
            }
        }
    }
    let snap = build_forge_live_lanes_snapshot();
    let mut state = PaletteState::new(Mode::New, Some(pane(1)), SESSION).with_launch(setup);
    state.refresh(candidates(&snap), true);
    (state, env)
}

fn build_team_row() -> PaletteState {
    let (mut state, env) = build_forge_team_state(false);
    type_chars(&mut state, "scout");
    run_fixture_team_preview(&mut state, &env);
    state
}

fn build_team_form() -> PaletteState {
    let (mut state, env) = build_forge_team_state(false);
    type_chars(&mut state, "forge");
    run_fixture_team_preview(&mut state, &env);
    state
}

fn build_team_where_picker() -> PaletteState {
    let (mut state, env) = build_forge_team_state(true);
    type_chars(&mut state, "forge");
    run_fixture_team_preview(&mut state, &env);
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    run_fixture_team_preview(&mut state, &env);
    state
}

fn seed_closed_reviewer_in_palette_launch(state: &mut PaletteState) {
    let snap = build_forge_live_lanes_snapshot();
    let now = fixture_now();
    let mut reviewer = closed_fixture_agent(
        "rev-palette-launch-1",
        "claude",
        "reviewer",
        "/workspace/worktrees/palette-launch",
        "palette-launch",
        "review palette launch diff",
        inbox_hours_ago(now, 1),
    );
    reviewer.team = Some("forge".to_owned());
    reviewer.role = Some("reviewer".to_owned());
    reviewer.channel = Some("palette-launch".to_owned());
    let rows = filter_closed_fixture(&snap, vec![reviewer], now, &[]);
    state.set_closed_state(ClosedState::Ready(rows));
}

fn build_team_form_partly_live() -> PaletteState {
    let (mut state, env) = build_forge_team_state(false);
    type_chars(&mut state, "forge -w palette-launch");
    run_fixture_team_preview(&mut state, &env);
    seed_closed_reviewer_in_palette_launch(&mut state);
    state
}

fn build_team_form_partly_live_prompt() -> PaletteState {
    let (mut state, env) = build_forge_team_state(false);
    type_chars(&mut state, "forge -w palette-launch 'check the error path'");
    run_fixture_team_preview(&mut state, &env);
    seed_closed_reviewer_in_palette_launch(&mut state);
    state
}

fn build_team_form_mixed_partly_live() -> PaletteState {
    let env = FixturePreviewEnv::new(
        "auto",
        &[("claude", "hooloovoo")],
        &[],
        &[("claude", "hooloovoo")],
        None,
    );
    env.write_accounts_cache(&[("claude@hooloovoo", RecordedLogin::LoggedIn, None)]);
    let rimz_home = PathBuf::from(std::env::var_os("RIMZ_HOME").expect("isolated RIMZ_HOME"));
    let agents_dir = rimz_home.join("agents");
    let teams_dir = rimz_home.join("teams");
    std::fs::create_dir_all(&agents_dir).expect("create isolated agents dir");
    std::fs::create_dir_all(&teams_dir).expect("create isolated teams dir");
    std::fs::write(
        agents_dir.join("worker.md"),
        "---\ndescription: Worker fixture.\nharness: claude\nmodel: sonnet\neffort: high\nmode: auto\n---\nWork.\n",
    )
    .expect("write worker.md");
    std::fs::write(
        teams_dir.join("mixed.md"),
        "---\ndescription: Mixed fixture team.\nlayout: 'coder/worker,worker'\nleader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: worker\n    owns: [Build]\n---\nMixed team.\n",
    )
    .expect("write mixed.md");
    let (config, sources) =
        MachineConfig::load_with_agent_spec_sources().expect("reload fixture config");
    let effective =
        rimz::config::effective::load(&config, &env.project).expect("reload fixture effective");
    let teams = load_teams(&config, &sources, Some(&effective), fixture_now());

    let mut setup = places8(seed_history6());
    setup.teams = teams;
    if let Some(trees) = setup.trees.as_mut()
        && !trees.iter().any(|tree| tree.name == "palette-launch")
    {
        trees.push(Tree {
            name: "palette-launch".to_owned(),
            path: PathBuf::from("/workspace/worktrees/palette-launch"),
            branch: "palette-launch".to_owned(),
        });
    }

    let root = PathBuf::from("/workspace/main");
    let root_lane: Lane = serde_json::from_value(serde_json::json!({
        "home": "trunk",
        "path": root.display().to_string(),
    }))
    .expect("fixture trunk lane");
    let (opener, opener_row) =
        fixture_snapshot_agent("root-1", "level-kernel", &root, &root_lane, None, None, 1);
    let wt = PathBuf::from("/workspace/worktrees/palette-launch");
    let wt_lane: Lane = serde_json::from_value(serde_json::json!({
        "home": "worktree",
        "path": wt.display().to_string(),
    }))
    .expect("fixture worktree lane");
    let (coder, coder_row) = fixture_snapshot_agent(
        "mixed-coder-0",
        "coder",
        &wt,
        &wt_lane,
        Some("mixed"),
        Some("coder"),
        10,
    );
    let mut snap = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(&root),
        vec![opener, coder],
        fixture_now(),
    )
    .with_project_root(Some(root.clone()))
    .with_worktree_roots(
        vec![root.clone(), wt.clone()],
        BTreeMap::from([(wt.clone(), "palette-launch".to_owned())]),
    );
    snap.worktree_groups = vec![
        fixture_actions_group(
            "root",
            "root",
            "worktree",
            &root,
            None,
            true,
            vec![opener_row],
        ),
        fixture_actions_group(
            "channel:palette-launch",
            "palette-launch",
            "channel",
            &wt,
            Some("mixed"),
            false,
            vec![coder_row],
        ),
    ]
    .into();

    let mut state = PaletteState::new(Mode::New, Some(pane(1)), SESSION).with_launch(setup);
    state.refresh(candidates(&snap), true);
    type_chars(&mut state, "mixed -w palette-launch");
    assert!(
        state.preview_requests_needed().is_empty(),
        "mixed team missing only plain cells must not request previews"
    );
    state
}

fn build_plan_view_team_partly_live() -> PaletteState {
    let mut state = build_team_form_partly_live();
    let t0 = Instant::now();
    let _ = state
        .open_plan_view(t0)
        .expect("plan_view_team_partly_live must open plan view");
    let mut plans: Vec<ExplainPlan> =
        serde_json::from_str(include_str!("fixtures/plan_view_team_explain.json"))
            .expect("plan_view_team explain JSON must deserialize");
    let mut reviewer = plans.remove(2);
    reviewer.cwd = "/workspace/worktrees/palette-launch".to_owned();
    state.set_plan_loaded_team_for_test(vec![reviewer], t0);
    state
}

fn build_team_peer_where_not_managed() -> PaletteState {
    let (mut state, env) = build_forge_team_state(false);
    type_chars(&mut state, "peer -w old-spike");
    env.create_unmanaged_worktree("old-spike");
    run_fixture_worktree_classifications(&mut state, &env);
    state
}

fn build_team_per_agent_flag() -> PaletteState {
    let (mut state, _env) = build_forge_team_state(false);
    type_chars(&mut state, "forge --model neon");
    state
}

fn build_plan_view_team() -> PaletteState {
    let mut state = build_team_form();
    let t0 = Instant::now();
    let _ = state
        .open_plan_view(t0)
        .expect("plan_view_team must open plan view");
    let plans: Vec<ExplainPlan> =
        serde_json::from_str(include_str!("fixtures/plan_view_team_explain.json"))
            .expect("plan_view_team explain JSON must deserialize");
    state.set_plan_loaded_team_for_test(plans, t0);
    state
}

fn build_mouse_click_select() -> PaletteState {
    let mut state = build_agents_inbox();
    let t0 = Instant::now();
    assert_eq!(
        click_text(&mut state, 100, 30, "@witty-lens", t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.entries()[state.selected].id, "witty-lens");
    state
}

fn build_mouse_click_header() -> PaletteState {
    let mut state = build_agents_populated();
    let t0 = Instant::now();
    let before = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    let (hx, hy) = find_text_cell(&before, "NEEDS YOU").expect("NEEDS YOU header");
    assert_eq!(click_at(&mut state, hx, hy, t0), None);
    assert_eq!(
        click_at(&mut state, 10, 26, t0 + Duration::from_millis(50)),
        None
    );
    let after = render_state_buffer_at(
        &mut state,
        100,
        30,
        true,
        Some(t0 + Duration::from_millis(100)),
        false,
    );
    assert_eq!(buffer_text(&after), buffer_text(&before));
    state
}

fn build_mouse_wheel_down() -> PaletteState {
    let mut state = build_agents_inbox();
    let t0 = Instant::now();
    let _ = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    for step in 0..3u64 {
        assert_eq!(
            wheel_at(
                &mut state,
                10,
                6,
                true,
                t0 + Duration::from_millis(step * 40)
            ),
            Some(KeyOutcome::Continue)
        );
    }
    assert_eq!(state.entries()[state.selected].id, "sure-vista");
    state
}

fn build_mouse_wheel_details() -> PaletteState {
    let mut state = build_agents_inbox();
    let t0 = Instant::now();
    let _ = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    for step in 0..3u64 {
        assert_eq!(
            wheel_at(
                &mut state,
                75,
                10,
                true,
                t0 + Duration::from_millis(step * 40)
            ),
            Some(KeyOutcome::Continue)
        );
    }
    let mut expected = build_mouse_wheel_down();
    assert_eq!(
        buffer_text(&render_state_buffer(&mut state, 100, 30, true)),
        buffer_text(&render_state_buffer(&mut expected, 100, 30, true))
    );
    state
}

fn build_mouse_tab_commands() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = build_agents_inbox();
    state.with_settings(fixture_settings_values(true));
    state.with_command_keymap(fixture_commands_keymap());
    state.with_command_history(fixture_command_history(now));
    let t0 = Instant::now();
    assert_eq!(
        click_text(&mut state, 100, 30, "@witty-lens", t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        click_text(
            &mut state,
            100,
            30,
            "> Commands",
            t0 + Duration::from_millis(100),
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Commands);
    state
}

fn build_mouse_tab_return_new() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain --model neon");
    let t0 = Instant::now();
    assert_eq!(
        click_text(&mut state, 100, 30, "Agents", t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Cards);
    assert_eq!(
        click_text(
            &mut state,
            100,
            30,
            "+ New",
            t0 + Duration::from_millis(100),
        ),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::New);
    assert_eq!(state.query, "+brain --model neon");
    state
}

fn build_mouse_picker_click_preview() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain");
    press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
    let t0 = Instant::now();
    assert_eq!(
        click_text(&mut state, 100, 30, "neon", t0),
        Some(KeyOutcome::Continue)
    );
    assert!(state.active_form_field().is_some());
    state
}

fn build_mouse_breadcrumb_back() -> PaletteState {
    let mut state = build_mouse_picker_click_preview();
    let t0 = Instant::now();
    assert_eq!(
        click_text(&mut state, 100, 30, "+ brain", t0),
        Some(KeyOutcome::Continue)
    );
    assert!(state.active_form_field().is_none());
    assert_eq!(state.query, "+brain");
    state
}

fn build_mouse_right_click_actions() -> PaletteState {
    let mut state = build_agents_inbox();
    let t0 = Instant::now();
    assert_eq!(
        right_click_text(&mut state, 100, 30, "@level-kernel", t0),
        Some(KeyOutcome::Continue)
    );
    assert!(state.card_actions().is_some());
    state
}

fn build_mouse_flags_toggle() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = commands_state_m5(
        Some(pane(2)),
        fixture_command_history(now),
        fixture_commands_keymap(),
    );
    type_chars(&mut state, "stats");
    for _ in 0..8 {
        press_key(&mut state, KeyCode::Tab, KeyModifiers::NONE);
        if state
            .command_field()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::Flags))
        {
            break;
        }
    }
    assert!(
        state
            .command_field()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::Flags))
    );
    let t0 = Instant::now();
    assert_eq!(
        click_text(&mut state, 60, 16, "--json", t0),
        Some(KeyOutcome::Continue)
    );
    assert!(state.query.contains("--json"));
    assert_eq!(
        click_text(
            &mut state,
            60,
            16,
            "--json",
            t0 + Duration::from_millis(100),
        ),
        Some(KeyOutcome::Continue)
    );
    assert!(!state.query.contains("--json"));
    assert!(
        state
            .command_field()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::Flags))
    );
    state
}

fn build_mouse_output_running_click() -> PaletteState {
    let mut state = build_output_running();
    let t0 = Instant::now();
    let before = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    let (ax, ay) = find_text_cell(&before, "Agents").expect("Agents tab");
    assert_eq!(click_at(&mut state, ax, ay, t0), None);
    let (bx, by) = find_text_cell(&before, "> agents logs").expect("output breadcrumb");
    assert_eq!(
        click_at(&mut state, bx, by, t0 + Duration::from_millis(50)),
        None
    );
    let after = render_state_buffer_at(
        &mut state,
        100,
        30,
        true,
        Some(t0 + Duration::from_millis(100)),
        false,
    );
    assert_eq!(buffer_text(&after), buffer_text(&before));
    state
}

fn build_mouse_act_running() -> PaletteState {
    let mut state = build_commands_act_running();
    let t0 = Instant::now();
    let before = render_state_buffer_at(&mut state, 60, 16, true, Some(t0), false);
    let (rx, ry) = find_text_cell(&before, "agents show").expect("agents show row");
    assert_eq!(click_at(&mut state, rx, ry, t0), None);
    assert_eq!(
        wheel_at(&mut state, rx, ry, true, t0 + Duration::from_millis(50)),
        None
    );
    let after = render_state_buffer_at(
        &mut state,
        60,
        16,
        true,
        Some(t0 + Duration::from_millis(100)),
        false,
    );
    assert_eq!(buffer_text(&after), buffer_text(&before));
    state
}

fn build_mouse_asks_guard() -> PaletteState {
    let mut state = build_new_where_not_managed();
    let t0 = Instant::now();
    let _ = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), true);
    let form_hit = state
        .frame_hits()
        .form_rows
        .first()
        .expect("New form row before ask")
        .clone();
    let args = begin_fixture_launch(&mut state);
    let ask = replay_channel_ask(|interaction| {
        rimz::utils::env::with_frame(
            BTreeMap::from([("HOME".to_owned(), "/workspace".to_owned())]),
            PathBuf::from("/workspace/rimz"),
            || {
                interaction
                    .unmanaged_checkout(
                        "old-spike",
                        Path::new("/workspace/rimz/../rimz-worktrees/old-spike"),
                    )
                    .expect("unmanaged checkout ask")
            },
        )
    });
    let t1 = t0 + Duration::from_secs(1);
    state.open_launch_ask_at(ask, &args, Some(t1));
    let buf_ask = render_state_buffer_at(&mut state, 100, 30, true, Some(t1), false);
    assert_eq!(
        click_at(
            &mut state,
            form_hit.columns.start,
            form_hit.rows.start,
            t1 + Duration::from_millis(100),
        ),
        None
    );
    let (yx, yy) = find_text_cell(&buf_ask, "yes, enter old-spike").expect("yes ask row");
    assert_eq!(
        click_at(&mut state, yx, yy, t1 + Duration::from_millis(150)),
        None
    );
    assert_eq!(
        state.launch_ask().expect("active launch ask").selected,
        AskChoice::Decline
    );
    assert_eq!(
        click_at(&mut state, yx, yy, t1 + Duration::from_millis(450)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(
        state.launch_ask().expect("active launch ask").selected,
        AskChoice::Accept
    );
    state
}

fn build_mouse_stale_refresh() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = build_agents_inbox();
    let t0 = Instant::now();
    let before = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    let (ox, oy) = find_text_cell(&before, "@witty-lens").expect("old third row @witty-lens");
    assert_eq!(
        state.frame_hits().hit_at(ox, oy),
        Some(HitTarget::Row(RowHitId::Entry("witty-lens".to_owned())))
    );

    let mut updated_snap = inbox_room_snapshot(now);
    let root = PathBuf::from("/workspace/main");
    let (mut fresh_row, mut fresh_agent) = inbox_fixture_agent(
        "fresh-ask",
        20,
        "claude",
        "fresh-ask",
        AgentStatus::Waiting,
        true,
        inbox_mins_ago(now, 15),
        AgentCard {
            ask_detail: Some("Bash: git status".to_owned()),
            description: Some("deploy check".to_owned()),
            model: Some("Opus 5.5".to_owned()),
            effort: Some("high".to_owned()),
            registered_at: Some(inbox_mins_ago(now, 20)),
            ..Default::default()
        },
    );
    fresh_row.worktree_branch = Some("main".to_owned());
    fresh_agent.worktree_path = Some(root.display().to_string());
    fresh_agent.open_ask = Some(OpenAsk {
        id: AskId::new(),
        kind: AskKind::Permission,
        detail: Some("Bash: git status".to_owned()),
        extra_questions: 0,
        native_key: None,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
        since: inbox_mins_ago(now, 15),
    });
    if let Some(pane_ref) = fresh_agent.pane.as_ref() {
        Arc::make_mut(&mut updated_snap.agent_panes).push(rimz::store::snapshot::PaneAgent {
            checkout: fresh_agent.lane_checkout().map(ToOwned::to_owned),
            root_lane: fresh_agent.in_trunk(),
            lane: fresh_agent.lane.clone(),
            kind: fresh_agent.kind.clone(),
            kind_ordinal: fresh_agent.kind_ordinal,
            name: fresh_agent.name.clone(),
            name_explicit: fresh_agent.name_explicit,
            profile: fresh_agent.profile.clone(),
            role: fresh_agent.role.clone(),
            channel: fresh_agent.channel.clone(),
            agent_id: Some(fresh_agent.agent_id.clone()),
            pane_id: pane_ref.pane_id.clone(),
            pane_pid: None,
            worktree_path: fresh_agent.worktree_path.clone(),
            worktree_branch: fresh_agent.worktree_branch.clone(),
        });
    }
    Arc::make_mut(&mut updated_snap.agents).push(fresh_agent);
    if let Some(root_group) = Arc::make_mut(&mut updated_snap.worktree_groups)
        .iter_mut()
        .find(|group| group.key == "root")
    {
        Arc::make_mut(&mut root_group.rows).push(fresh_row);
    }

    let t1 = t0 + Duration::from_secs(1);
    let roster = room_roster_with_root_at(&updated_snap, updated_snap.project_root.as_deref(), now);
    let _ = refresh_with(&mut state, roster, 100, 30, t1);
    assert_eq!(
        state.frame_hits().hit_at(ox, oy),
        Some(HitTarget::Row(RowHitId::Entry("level-kernel".to_owned())))
    );
    assert_eq!(
        click_at(&mut state, ox, oy, t1 + Duration::from_millis(100)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.entries()[state.selected].id, "witty-lens");
    state
}

fn build_mouse_keys_row() -> PaletteState {
    let now = inbox_fixture_now();
    let snap = inbox_room_snapshot(now);
    let mut state = build_keys_list();
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    state.with_command_keymap(fixture_commands_keymap());
    state.with_command_history(fixture_command_history(now));
    let t0 = Instant::now();
    assert_eq!(
        double_click_text(&mut state, 100, 30, "Commands palette", t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.mode(), Mode::Commands);
    state
}

fn build_mouse_too_small() -> PaletteState {
    let mut state = build_agents_populated();
    let t0 = Instant::now();
    let before = render_state_buffer_at(&mut state, 30, 6, true, Some(t0), false);
    assert!(state.frame_hits().is_empty());
    assert_eq!(click_at(&mut state, 5, 2, t0), None);
    let after = render_state_buffer_at(
        &mut state,
        30,
        6,
        true,
        Some(t0 + Duration::from_millis(50)),
        false,
    );
    assert_eq!(buffer_text(&after), buffer_text(&before));
    state
}

fn build_mouse_keys_excluded_custom() -> PaletteState {
    let mut state = build_keys_custom_excluded();
    let t0 = Instant::now();
    let before = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    assert_eq!(double_click_text(&mut state, 100, 30, "Alt+y", t0), None);
    assert_eq!(state.mode(), Mode::Keys);
    let after = render_state_buffer_at(
        &mut state,
        100,
        30,
        true,
        Some(t0 + Duration::from_millis(200)),
        false,
    );
    assert_eq!(buffer_text(&after), buffer_text(&before));
    state
}

fn build_mouse_catalog_late() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = PaletteState::new(Mode::Commands, None, SESSION);
    state.defer_catalog_load();
    state.with_settings(fixture_settings_values(false));
    state.with_command_history(fixture_command_history(now));
    state.refresh_room_at(RoomRoster::default(), true, now);
    state.ensure_commands_loaded(now);
    let t0 = Instant::now();
    let before = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    let (sx, sy) = find_text_cell(&before, "Theme style").expect("pre-catalog Theme style row");
    assert_eq!(
        state.frame_hits().hit_at(sx, sy),
        Some(HitTarget::Row(RowHitId::Entry(
            "setting:theme.style".to_owned()
        )))
    );
    let cache = Arc::new(CommandCatalogCache::build(fixture_commands_keymap()));
    let generation = state.keys_generation();
    assert!(matches!(
        state.finish_catalog_load(cache, generation),
        CatalogLoadApply::Applied { dirty: true }
    ));
    let t1 = t0 + Duration::from_secs(1);
    let _ = render_state_buffer_at(&mut state, 100, 30, true, Some(t1), false);
    assert_ne!(
        state.frame_hits().hit_at(sx, sy),
        Some(HitTarget::Row(RowHitId::Entry(
            "setting:theme.style".to_owned()
        )))
    );
    assert_eq!(
        click_at(&mut state, sx, sy, t1 + Duration::from_millis(100)),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.entries()[state.selected].id, "setting:theme.style");
    state
}

fn build_mouse_form_click_model() -> PaletteState {
    let mut state = build_new_profiles();
    let t0 = Instant::now();
    let _ = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    let hit = state
        .frame_hits()
        .form_rows
        .iter()
        .find(|row| row.target == FormRowTarget::NewField(FormField::Model))
        .expect("model form row in New details")
        .clone();
    assert_eq!(
        click_at(&mut state, hit.columns.start + 1, hit.rows.start, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.active_form_field(), Some(FormField::Model));
    state
}

fn build_mouse_strip_tab() -> PaletteState {
    let mut state = build_new_profiles();
    let t0 = Instant::now();
    let _ = render_state_buffer_at(&mut state, 60, 16, true, Some(t0), false);
    let strip = state.frame_hits().strip.expect("New strip at 60x16");
    assert!(strip.opens_tab);
    assert_eq!(
        click_at(&mut state, strip.rect.x + 1, strip.rect.y, t0),
        Some(KeyOutcome::Continue)
    );
    assert_eq!(state.active_form_field(), Some(FormField::Model));
    state
}

fn fixture_worktree_list_lines_tall() -> Vec<String> {
    let mut lines = fixture_worktree_list_lines();
    lines.extend(
        [
            "guard-window         guard-window         -   landed            @yagni#guard-window",
            "handoff-modes        handoff-modes        -   landed            @coder#handoff-modes",
            "history-rank         history-rank         -   unlanded          @scout#history-rank",
            "inbox-ages           inbox-ages           -   landed            @triager#inbox-ages",
            "key-registry         key-registry         -   landed            @yagni#key-registry",
            "lane-badge           lane-badge           -   unlanded          @coder#lane-badge",
            "launch-receipt       launch-receipt       -   landed            team forge",
            "layout-fold          layout-fold          -   landed            @yagni#layout-fold",
            "list-scroll          list-scroll          -   unlanded          -",
            "loop-columns         loop-columns         -   landed            @reviewer#loop-columns",
            "modal-footer         modal-footer         -   landed            -",
            "mouse-coalesce       mouse-coalesce       -   unlanded          @coder#mouse-coalesce",
            "native-keys          native-keys          -   landed            @triager#native-keys",
            "notice-owner         notice-owner         -   landed            @yagni#notice-owner",
            "output-wrap          output-wrap          -   unlanded          @scout#output-wrap",
            "palette-mouse        palette-mouse        -   unlanded          team forge",
            "picker-identities    picker-identities    -   landed            @coder#picker-identities",
            "plan-scroll          plan-scroll          -   landed            -",
            "prompt-cursor        prompt-cursor        -   unlanded          @coder#prompt-cursor",
            "quick-settings       quick-settings       -   landed            @yagni#quick-settings",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    lines
}

fn build_mouse_output_wheel() -> PaletteState {
    let mut state = build_output_done();
    let view = state.output_view_mut().expect("output view");
    view.set_lines_for_test(fixture_worktree_list_lines_tall(), 0);
    let t0 = Instant::now();
    let _ = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    for step in 0..5u64 {
        assert_eq!(
            wheel_at(
                &mut state,
                20,
                10,
                true,
                t0 + Duration::from_millis(step * 30),
            ),
            Some(KeyOutcome::Continue)
        );
    }
    for step in 0..2u64 {
        assert_eq!(
            wheel_at(
                &mut state,
                20,
                10,
                false,
                t0 + Duration::from_millis((5 + step) * 30),
            ),
            Some(KeyOutcome::Continue)
        );
    }
    let view = state.output_view().expect("output view");
    assert_eq!(view.scroll.offset, 9);
    assert!(!view.follow);
    assert!(matches!(
        view.status,
        OutputStatus::Exited { code: Some(0), .. }
    ));
    state
}

fn build_mouse_prompt_cursor() -> PaletteState {
    let mut state = ready_new_with(FoldedHistory::default());
    type_chars(&mut state, "brain -w engine-dedup");
    press_key(&mut state, KeyCode::BackTab, KeyModifiers::SHIFT);
    type_chars(
        &mut state,
        "check every mouse target against keyboard Enter",
    );
    press_key(&mut state, KeyCode::Char('j'), KeyModifiers::CONTROL);
    type_chars(&mut state, "place cursor here on line two at column five");
    press_key(&mut state, KeyCode::Char('j'), KeyModifiers::CONTROL);
    type_chars(&mut state, "and confirm double-click never launches");

    let t0 = Instant::now();
    let _ = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    let rect = state
        .frame_hits()
        .prompt_text_rect
        .expect("prompt text rect");
    let (cx, cy) = (rect.x + 4, rect.y + 1);
    assert_eq!(click_at(&mut state, cx, cy, t0), Some(KeyOutcome::Continue));
    let _ = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), true);
    assert_eq!(
        click_at(&mut state, cx, cy, t0 + Duration::from_millis(120)),
        None
    );
    let editor = state.prompt_editor().expect("prompt editor stays open");
    assert_eq!(editor.area.cursor_position(rect), Some((cx, cy)));
    assert!(!state.is_launching());
    state
}

fn build_mouse_commands_arg_click() -> PaletteState {
    let mut state = build_commands_fresh();
    type_chars(&mut state, "stats");
    let t0 = Instant::now();
    let _ = render_state_buffer_at(&mut state, 100, 30, true, Some(t0), false);
    let window_hit = state
        .frame_hits()
        .form_rows
        .iter()
        .find(|row| {
            row.target == FormRowTarget::CommandField(CommandFormFieldId::Arg("window".to_owned()))
        })
        .expect("window form row in Commands details")
        .clone();
    assert_eq!(
        click_at(
            &mut state,
            window_hit.columns.start + 1,
            window_hit.rows.start,
            t0,
        ),
        Some(KeyOutcome::Continue)
    );
    assert!(
        state.command_field().is_some_and(|field| {
            field.field_id == CommandFormFieldId::Arg("window".to_owned())
        })
    );
    let _ = render_state_buffer_at(
        &mut state,
        100,
        30,
        true,
        Some(t0 + Duration::from_millis(50)),
        true,
    );
    assert_eq!(
        click_text(&mut state, 100, 30, "week", t0 + Duration::from_millis(100)),
        Some(KeyOutcome::Continue)
    );
    let flags_hit = state
        .frame_hits()
        .form_rows
        .iter()
        .find(|row| row.target == FormRowTarget::CommandField(CommandFormFieldId::Flags))
        .expect("flags form row in Commands details")
        .clone();
    assert_eq!(
        click_at(
            &mut state,
            flags_hit.columns.start + 1,
            flags_hit.rows.start,
            t0 + Duration::from_millis(200),
        ),
        Some(KeyOutcome::Continue)
    );
    assert!(state.query.contains("--window week"));
    assert!(
        state
            .command_field()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::Flags))
    );
    let _ = render_state_buffer_at(
        &mut state,
        100,
        30,
        true,
        Some(t0 + Duration::from_millis(200)),
        true,
    );
    assert_eq!(
        click_text(
            &mut state,
            100,
            30,
            "--json",
            t0 + Duration::from_millis(300),
        ),
        Some(KeyOutcome::Continue)
    );
    assert!(state.query.contains("--json"));
    assert_eq!(
        click_text(
            &mut state,
            100,
            30,
            "--json",
            t0 + Duration::from_millis(400),
        ),
        Some(KeyOutcome::Continue)
    );
    assert!(!state.query.contains("--json"));
    assert!(state.query.contains("--window week"));
    assert!(
        state
            .command_field()
            .is_some_and(|field| matches!(field.kind, CommandPickerKind::Flags))
    );
    state
}

fn build_mouse_settings_wheel_preview() -> PaletteState {
    let mut state = build_commands_catalog();
    let t0 = Instant::now();
    assert_eq!(
        double_click_text(&mut state, 100, 30, "Theme", t0),
        Some(KeyOutcome::Continue)
    );
    assert!(
        state
            .setting_picker()
            .is_some_and(|picker| picker.setting.key == "theme.scheme")
    );
    let _ = render_state_buffer_at(
        &mut state,
        100,
        30,
        true,
        Some(t0 + Duration::from_millis(200)),
        true,
    );
    for step in 0..3u64 {
        assert_eq!(
            wheel_at(
                &mut state,
                15,
                10,
                true,
                t0 + Duration::from_millis(250 + step * 30),
            ),
            Some(KeyOutcome::Continue)
        );
    }
    let preview = state
        .preview_theme_scheme()
        .expect("wheeling theme picker previews a scheme");
    assert_ne!(preview, "TokyoNight Night");
    state
}

pub(super) fn shared_role_fixture_state(mode: Mode, opener: Option<PaneId>) -> PaletteState {
    let now = inbox_fixture_now();
    let root = PathBuf::from("/workspace/main");
    let wt_probe = PathBuf::from("/workspace/worktrees/probe");
    let wt_fail = PathBuf::from("/workspace/worktrees/lane-fail");
    let wt_cont = PathBuf::from("/workspace/worktrees/lane-cont");
    let wt_closed = PathBuf::from("/workspace/worktrees/lane-closed");
    let wt_done = PathBuf::from("/workspace/worktrees/lane-done");

    let make_seat = |id: &str,
                     pane_num: u32,
                     role: Option<&str>,
                     petname: &str,
                     explicit_name: bool,
                     team: Option<&str>,
                     lane_name: &str,
                     wt_path: &Path,
                     status: AgentStatus,
                     unread: bool,
                     mins_ago: i64,
                     desc: &str,
                     ask: Option<&str>| {
        let mut card = AgentCard {
            status,
            description: Some(desc.to_owned()),
            team: team.map(str::to_owned),
            model: Some("Sonnet 4.6".to_owned()),
            effort: Some("xhigh".to_owned()),
            registered_at: Some(inbox_mins_ago(now, mins_ago + 1)),
            ..Default::default()
        };
        if let Some(ask_text) = ask {
            card.ask_detail = Some(ask_text.to_owned());
        }
        let (mut r, mut a) = inbox_fixture_agent(
            id,
            pane_num,
            "claude",
            petname,
            status,
            unread,
            inbox_mins_ago(now, mins_ago),
            card,
        );
        if let Some(ask_text) = ask {
            a.open_ask = Some(OpenAsk {
                id: AskId::new(),
                kind: AskKind::Permission,
                detail: Some(ask_text.to_owned()),
                extra_questions: 0,
                native_key: None,
                granted_mode: None,
                since: inbox_mins_ago(now, mins_ago),
                permission_tool: None,
                plan_excerpt: None,
            });
        }
        r.worktree_path = Some(wt_path.display().to_string());
        r.worktree_branch = Some(lane_name.to_owned());
        r.channel = Some(lane_name.to_owned());
        a.name = Some(petname.to_owned());
        a.name_explicit = explicit_name;
        a.role = role.map(str::to_owned);
        a.team = team.map(str::to_owned);
        a.worktree_path = Some(wt_path.display().to_string());
        a.worktree_branch = Some(lane_name.to_owned());
        a.channel = Some(lane_name.to_owned());
        rimz::testkit::set_own_lane(&mut a);
        r.lane = a.lane.clone();
        (r, a)
    };

    let (coder_probe_r, coder_probe_a) = make_seat(
        "coder-probe-id",
        1,
        Some("coder"),
        "still-maple",
        false,
        Some("forge"),
        "probe",
        &wt_probe,
        AgentStatus::Waiting,
        false,
        54,
        "check cargo xtask gate",
        Some("Bash: cargo xtask check"),
    );
    let (rev_probe_r, rev_probe_a) = make_seat(
        "rev-probe-id",
        2,
        Some("reviewer"),
        "quiet-birch",
        false,
        Some("forge"),
        "probe",
        &wt_probe,
        AgentStatus::Success,
        true,
        19,
        "review PR #91",
        None,
    );
    let (fail_r, fail_a) = make_seat(
        "fail-agent-id",
        3,
        None,
        "fail-agent",
        true,
        None,
        "lane-fail",
        &wt_fail,
        AgentStatus::Failed,
        false,
        54,
        "run failing build",
        None,
    );
    let bash_r = inbox_fixture_process(
        "proc-bash",
        8,
        "bash",
        &root,
        inbox_mins_ago(now, 15),
        ProcessState::Idle,
    );
    let (coder_cont_r, coder_cont_a) = make_seat(
        "coder-cont-id",
        4,
        Some("coder"),
        "bright-oak",
        false,
        Some("forge"),
        "lane-cont",
        &wt_cont,
        AgentStatus::Success,
        true,
        54,
        "coder on lane-cont",
        None,
    );
    let (rev_cont_r, rev_cont_a) = make_seat(
        "rev-cont-id",
        5,
        Some("reviewer"),
        "clear-reed",
        false,
        Some("forge"),
        "lane-cont",
        &wt_cont,
        AgentStatus::Idle,
        false,
        36,
        "reviewer on lane-cont",
        None,
    );
    let (closed_solo_live_r, closed_solo_live_a) = make_seat(
        "closed-solo-live-id",
        6,
        None,
        "closed-solo",
        true,
        None,
        "lane-closed",
        &wt_closed,
        AgentStatus::Idle,
        false,
        35,
        "work before pause",
        None,
    );
    let (done_r, done_a) = make_seat(
        "done-agent-id",
        7,
        None,
        "done-agent",
        true,
        None,
        "lane-done",
        &wt_done,
        AgentStatus::Success,
        true,
        54,
        "summarize finished work",
        None,
    );

    let mut g_probe = inbox_fixture_group(
        "channel:probe",
        "probe",
        Some("probe"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![coder_probe_r, rev_probe_r],
    );
    g_probe.team = Some("forge".to_owned());
    g_probe.ci = Some(WorktreeCi::Passing);
    g_probe.pr_number = Some(91);
    g_probe.pr_state = Some(WorktreePrState::Open);
    g_probe.place = Some(SidebarPlace {
        path: wt_probe.clone(),
        foreign: false,
    });

    let mut g_fail = inbox_fixture_group(
        "channel:lane-fail",
        "lane-fail",
        Some("lane-fail"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![fail_r],
    );
    g_fail.place = Some(SidebarPlace {
        path: wt_fail.clone(),
        foreign: false,
    });

    let mut g_root = inbox_fixture_group(
        "root",
        "root",
        Some("main"),
        SidebarWorktreeKind::Worktree,
        true,
        vec![bash_r],
    );
    g_root.ci = Some(WorktreeCi::Passing);
    g_root.place = Some(SidebarPlace {
        path: root.clone(),
        foreign: false,
    });

    let mut g_cont = inbox_fixture_group(
        "channel:lane-cont",
        "lane-cont",
        Some("lane-cont"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![coder_cont_r, rev_cont_r],
    );
    g_cont.team = Some("forge".to_owned());
    g_cont.place = Some(SidebarPlace {
        path: wt_cont.clone(),
        foreign: false,
    });

    let mut g_closed = inbox_fixture_group(
        "channel:lane-closed",
        "lane-closed",
        Some("lane-closed"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![closed_solo_live_r],
    );
    g_closed.place = Some(SidebarPlace {
        path: wt_closed.clone(),
        foreign: false,
    });

    let mut g_done = inbox_fixture_group(
        "channel:lane-done",
        "lane-done",
        Some("lane-done"),
        SidebarWorktreeKind::Worktree,
        false,
        vec![done_r],
    );
    g_done.place = Some(SidebarPlace {
        path: wt_done.clone(),
        foreign: false,
    });

    let mut channels = BTreeMap::new();
    channels.insert(wt_probe, "probe".to_owned());
    channels.insert(wt_fail, "lane-fail".to_owned());
    channels.insert(wt_cont, "lane-cont".to_owned());
    channels.insert(wt_closed, "lane-closed".to_owned());
    channels.insert(wt_done, "lane-done".to_owned());

    let ws = WorkspaceId::from_project_root(&root);
    let mut snap = SidebarSnapshot::build_with_agents(
        ws,
        vec![
            coder_probe_a,
            rev_probe_a,
            fail_a,
            coder_cont_a,
            rev_cont_a,
            closed_solo_live_a,
            done_a,
        ],
        now,
    );
    snap.project_root = Some(root);
    snap.worktree_channels = channels;
    snap.worktree_groups = vec![g_probe, g_fail, g_root, g_cont, g_closed, g_done].into();

    let mut rev_old = closed_fixture_agent(
        "rev-old-spike",
        "claude",
        "quiet-moss",
        "/workspace/worktrees/old-spike",
        "old-spike",
        "review the old spike",
        inbox_hours_ago(now, 2),
    );
    rev_old.name_explicit = false;
    rev_old.team = Some("forge".to_owned());
    rev_old.role = Some("reviewer".to_owned());
    rev_old.channel = Some("old-spike".to_owned());
    rev_old.model = Some("Sonnet 4.6".to_owned());
    rev_old.effort = Some("xhigh".to_owned());
    rimz::testkit::set_own_lane(&mut rev_old);

    let mut closed_muted = closed_fixture_agent(
        "closed-muted-id",
        "claude",
        "closed-muted",
        "/workspace/worktrees/lane-muted",
        "lane-muted",
        "work on deleted lane",
        inbox_mins_ago(now, 5),
    );
    closed_muted.channel = Some("lane-muted".to_owned());
    rimz::testkit::set_own_lane(&mut closed_muted);

    let mut closed_solo = closed_fixture_agent(
        "closed-solo",
        "claude",
        "closed-solo",
        "/workspace/worktrees/lane-closed",
        "lane-closed",
        "work before pause",
        inbox_mins_ago(now, 6),
    );
    closed_solo.channel = Some("lane-closed".to_owned());
    rimz::testkit::set_own_lane(&mut closed_solo);

    let mut audit_agents: Vec<AgentState> = snap.agents.iter().cloned().collect();
    audit_agents.extend([rev_old, closed_muted, closed_solo]);
    let closed_rows = filter_closed_fixture(
        &snap,
        audit_agents,
        now,
        &["/workspace/worktrees/lane-muted"],
    );

    let mut state = PaletteState::new(mode, opener, SESSION);
    state.refresh_room_at(
        room_roster_with_root_at(&snap, snap.project_root.as_deref(), now),
        true,
        now,
    );
    state.set_closed_state(ClosedState::Ready(closed_rows));
    state
}

fn build_agents_inbox_shared_role() -> PaletteState {
    shared_role_fixture_state(Mode::Cards, None)
}

fn agents_fail_under_keymap(keymap: &str) -> PaletteState {
    let config = format!("[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"{keymap}\"\n");
    let machine: MachineConfig = toml::from_str(&config).expect("bundled keymap config");
    let mut state = shared_role_fixture_state(Mode::Cards, None);
    state.with_keys_data(KeysData::from_machine(&machine));
    type_chars(&mut state, "fail");
    state
}

fn press_event(state: &mut PaletteState, code: KeyCode, mods: KeyModifiers) {
    state.handle_event(Event::Key(KeyEvent::new(code, mods)), 10, None);
}

fn build_agents_prefix_pending() -> PaletteState {
    let mut state = agents_fail_under_keymap("rimz");
    press_event(&mut state, KeyCode::Char('p'), KeyModifiers::ALT);
    state
}

fn build_agents_prefix_pending_tmux() -> PaletteState {
    let mut state = agents_fail_under_keymap("tmux");
    press_event(&mut state, KeyCode::Char('b'), KeyModifiers::CONTROL);
    state
}

fn build_agents_prefix_unbound() -> PaletteState {
    let mut state = build_agents_prefix_pending();
    press_event(&mut state, KeyCode::Char('z'), KeyModifiers::NONE);
    state
}

fn build_agents_search_address() -> PaletteState {
    let mut state = shared_role_fixture_state(Mode::Cards, None);
    state.set_query("coder#lane".to_owned());
    state
}

fn build_agents_search_tokens() -> PaletteState {
    let mut state = shared_role_fixture_state(Mode::Cards, None);
    state.set_query("lane cont".to_owned());
    state
}

fn build_agents_closed_shared_role() -> PaletteState {
    let mut state = shared_role_fixture_state(Mode::Cards, None);
    select_closed_session(&mut state, "rev-old-spike");
    state
}

fn build_commands_for_closed() -> PaletteState {
    write_fixture_forge_team();
    let now = inbox_fixture_now();
    let mut state = build_agents_closed_seat();
    press_key(&mut state, KeyCode::Up, KeyModifiers::NONE);
    press_key(&mut state, KeyCode::Down, KeyModifiers::NONE);
    type_chars(&mut state, ">");
    state.with_command_keymap(fixture_commands_keymap());
    state.with_command_history(fixture_command_history(now));
    load_actions_seats(&mut state);
    state
}

fn build_commands_for_shared_role() -> PaletteState {
    let now = inbox_fixture_now();
    let mut state = shared_role_fixture_state(Mode::Commands, Some(pane(1)));
    state.with_command_keymap(fixture_commands_keymap());
    state.with_command_history(fixture_command_history(now));
    state
}
