//! The `rimz doctor` report as pure data: one [`DoctorReport`] assembled by the
//! `collect_*` functions in the sibling modules, then either serialized to JSON
//! or handed to [`super::render`] for the human report. Typed states (a `false`
//! `fits`, an `ItemState::Changed`, a `HookStatus::NotInstalled`) carry the verdict;
//! the glyph-and-color mapping lives entirely in the renderer.

use std::path::PathBuf;

use jiff::Timestamp;
use serde::Serialize;

use rimz::agents::AgentStatus;
use rimz::diag::record::DiagSeverity;
use rimz::ids::MuxName;
use rimz::trust::{ItemKind, ItemState};
use rimz::workspace::RootClass;

/// A section that reads live state: the gathered value, or why it was
/// unavailable. Externally tagged, so JSON reads `{"ready": …}` or
/// `{"unavailable": {"error": "…"}}`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Probe<T> {
    Ready(T),
    Unavailable {
        error: String,
        #[serde(skip)]
        diagnosis: Option<rimz::config::ConfigFileDiagnosis>,
    },
}

/// The whole report. Workspace-scoped sections are `None` when the workspace
/// could not be resolved at all.
#[derive(Debug, Serialize)]
pub(super) struct DoctorReport {
    pub(super) schema: &'static str,
    pub(super) audit: bool,
    pub(super) version: &'static str,
    pub(super) host: Host,
    pub(super) workspace: Probe<Workspace>,
    pub(super) mux: Probe<Mux>,
    pub(super) terminal: Terminal,
    pub(super) home: Home,
    pub(super) machine_config: MachineConfigHealth,
    pub(super) packs: Probe<rimz::packs::CheckoutReport>,
    pub(super) sandbox: Sandbox,
    pub(super) hibernate: rimz::harness::hibernate::PreflightReport,
    pub(super) hooks: Vec<HookRow>,
    pub(super) prompt_cache_fallback: PromptCacheFallback,
    pub(super) soft_compact_skips: Vec<SoftCompactSkipRow>,
    pub(super) mcp_servers: Vec<McpServerRow>,
    pub(super) customization_budgets: Vec<CustomizationBudgetRow>,
    pub(super) accounts: Probe<Accounts>,
    pub(super) plugins: Vec<PluginRow>,
    pub(super) loop_tasks: LoopTasks,
    pub(super) lsp: Probe<Lsp>,
    pub(super) remote_control: RemoteControl,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) disk_usage: Option<Storage>,
    pub(super) temp_units: Probe<rimz::harness::tmp_floor::TempUnits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) protocols: Option<Protocols>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) trust: Option<Probe<Trust>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) folder_trust: Option<Probe<FolderTrust>>,
    pub(super) empty_dir: EmptyDir,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) agents: Option<AgentRollup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) history_cleared_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) messages: Option<Probe<Messages>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) diagnostics: Option<Diagnostics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) last_incident: Option<LastIncident>,
}

#[derive(Debug, Serialize)]
pub(super) struct FolderTrust {
    pub(super) rows: Vec<crate::cli::folder_trust::Row>,
}

#[derive(Debug, Serialize)]
pub(super) struct EmptyDir {
    pub(super) rows: Vec<EmptyDirRow>,
    pub(super) check: Probe<()>,
    #[serde(skip)]
    pub(super) check_fix: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) profiles_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct EmptyDirRow {
    #[serde(flatten)]
    pub(super) trust: crate::cli::folder_trust::Row,
    pub(super) profiles: Vec<String>,
    #[serde(skip)]
    pub(super) cause: EmptyDirCause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum EmptyDirCause {
    Restricted,
    NotGrantable,
    WiderKey,
    ExactKey,
}

#[derive(Debug, Serialize)]
pub(super) struct Lsp {
    pub(super) checks: Vec<rimz::lsp::broker::probe::Check>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) checks_error: Option<String>,
    pub(super) servers: Vec<LspServer>,
    pub(super) last_refusal: Option<rimz::diag::lsp::Record>,
}

#[derive(Debug, Serialize)]
pub(super) struct LspServer {
    pub(super) entry: rimz::lsp::registry::Entry,
    pub(super) rss_bytes: u64,
    pub(super) swap_bytes: u64,
}

#[derive(Debug, Serialize)]
pub(super) struct Sandbox {
    pub(super) mode: rimz::config::Isolation,
    pub(super) scoped_fallbacks: Vec<String>,
    pub(super) path: Option<std::path::PathBuf>,
    pub(super) version: Option<String>,
    pub(super) error: Option<String>,
}

/// Where RimZ keeps its files, and the pre-home roots it no longer reads.
#[derive(Debug, Serialize)]
pub(super) struct Home {
    pub(super) path: String,
    pub(super) from_env: bool,
    /// `RIMZ_AGENTS_HOME`, when set: it still narrows where definitions are
    /// read, but `RIMZ_HOME` is the supported override.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) agents_home_override: Option<String>,
    pub(super) legacy_roots: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fix: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct MachineConfigHealth {
    pub(super) broken_files: Vec<MachineConfigProblem>,
    /// Each loaded definition or harness base whose named native tool outranks a blanket RimZ
    /// grant, with each warning it carries.
    pub(super) definition_warnings: Vec<DefinitionWarning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) launch_middleware: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) launch_middleware_checks: Vec<LaunchMiddlewareCheck>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) data_sources: Vec<DataSourceHealth>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) data_sources_unscheduled: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct DataSourceHealth {
    pub(super) name: String,
    pub(super) command: Vec<String>,
    pub(super) every: String,
    pub(super) verdict: DataSourceVerdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) age_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DataSourceVerdict {
    Ok,
    NeverRun,
    Failed,
}

#[derive(Debug, Serialize)]
pub(super) struct LaunchMiddlewareCheck {
    pub(super) stem: String,
    pub(super) file: String,
    pub(super) ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct DefinitionWarning {
    pub(super) path: String,
    pub(super) message: String,
}

#[derive(Debug, Serialize)]
pub(super) struct MachineConfigProblem {
    pub(super) path: String,
    pub(super) error: String,
    #[serde(skip)]
    pub(super) diagnosis: Option<rimz::config::ConfigFileDiagnosis>,
    #[serde(skip)]
    pub(super) kind: MachineConfigProblemKind,
}

#[derive(Debug)]
pub(super) enum MachineConfigProblemKind {
    Definition,
    Parse,
    Unreadable,
    Semantic,
}

#[derive(Debug, Serialize)]
pub(super) struct LastIncident {
    pub(super) cause: &'static str,
    pub(super) at: Timestamp,
    pub(super) lost_agents: Vec<IncidentAgent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) recovered: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) forensics: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct IncidentAgent {
    pub(super) kind: String,
    pub(super) name: Option<String>,
    pub(super) agent_id: String,
}

/// Host/process identity: who is running doctor and from which binary — the
/// facts that pin a workspace to an OS user and a rimz install.
#[derive(Debug, Serialize)]
pub(super) struct Host {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) user: Option<String>,
    pub(super) uid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) binary: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct Terminal {
    pub(super) theme_mode: rimz::config::ThemeMode,
    pub(super) truecolor_advertised: bool,
    pub(super) resolved_depth: &'static str,
    pub(super) colorterm: Option<String>,
    pub(super) term: Option<String>,
    pub(super) terminfo_truecolor: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fix: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct Workspace {
    pub(super) workspace_id: String,
    pub(super) project_root: String,
    pub(super) root_class: RootClass,
    pub(super) worktree_root: String,
    pub(super) worktree_branch: Option<String>,
    pub(super) session_name: String,
    pub(super) sock_headroom: Probe<SockBudget>,
}

/// Per-request socket-path budget; `fits == false` is the alarm.
#[derive(Debug, Serialize)]
pub(super) struct SockBudget {
    pub(super) fits: bool,
    pub(super) used: usize,
    pub(super) limit: usize,
    pub(super) dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) remedy: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct LegacySession {
    pub(super) session: String,
    pub(super) socket: String,
    /// Session-scoped, so unrelated sessions on that server are untouched.
    pub(super) fix: String,
}

#[derive(Debug, Serialize)]
pub(super) struct Mux {
    pub(super) name: MuxName,
    pub(super) version: Version,
    pub(super) capabilities: Capabilities,
    pub(super) binaries: MuxBinaries,
    pub(super) log: MuxLog,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) room: Option<Room>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) room_keys: Option<RoomKeys>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) presence_plugins: Option<Probe<PresencePlugins>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) zellij_socket: Option<ZellijSocket>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) socket: Option<String>,
    /// A same-named RimZ session stranded on the user's default tmux server by
    /// a release predating the managed endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) legacy_session: Option<LegacySession>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) session_health: Option<Probe<SessionHealth>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) duplicate_sessions: Option<Probe<DuplicateSessions>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) presence: Option<Presence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) topology_writer: Option<TopologyWriterHealth>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ttyd: Option<Probe<TtydWeb>>,
}

#[derive(Debug, Serialize)]
pub(super) struct Room {
    pub(super) skipped: Vec<rimz::workspace::record::SkippedSetting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) agent_shell: Option<AgentShellLookup>,
    pub(super) session_name: String,
    pub(super) selected_state: RoomState,
    pub(super) live_on: Vec<MuxName>,
    pub(super) conflict: bool,
    pub(super) zellij: RoomState,
    pub(super) tmux: RoomState,
}

#[derive(Debug, Serialize)]
pub(super) struct RoomKeys {
    pub(super) saved: String,
    pub(super) bound: String,
    #[serde(flatten)]
    pub(super) state: RoomKeysState,
    #[serde(skip)]
    pub(super) checked_at_ms: u64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum RoomKeysState {
    Bound,
    Pending,
    JustSent {
        sent_at_ms: u64,
    },
    NotTaken {
        #[serde(skip_serializing_if = "Option::is_none")]
        sent_at_ms: Option<u64>,
    },
    AwaitingClient,
}

#[derive(Debug, Serialize)]
pub(super) struct AgentShellLookup {
    pub(super) name: String,
    pub(super) path: Option<String>,
    pub(super) saved: bool,
    #[serde(skip)]
    pub(super) missing_saved_path: Option<String>,
    pub(super) also_on_path: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum RoomState {
    Live,
    Exited,
    Absent,
    Unavailable { error: String },
}

#[derive(Debug, Serialize)]
pub(super) struct TtydWeb {
    pub(super) path: String,
    pub(super) version: String,
}

#[derive(Debug, Serialize)]
pub(super) struct MuxBinaries {
    pub(super) active: Option<MuxBinaryRow>,
    pub(super) duplicates: Vec<MuxBinaryRow>,
    pub(super) server_mismatches: Vec<ServerMismatchRow>,
}

#[derive(Debug, Serialize)]
pub(super) struct MuxBinaryRow {
    pub(super) path: String,
    pub(super) version: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct ServerMismatchRow {
    pub(super) pid: u32,
    pub(super) exe: String,
    pub(super) deleted: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum MuxLog {
    Ready {
        path: String,
        scope: LogScope,
        size_bytes: u64,
        scanned_bytes: u64,
        logical_records: usize,
        /// Records the `rimz doctor --clear` watermark held out of the verdict.
        records_before_cutoff: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        since: Option<Timestamp>,
        problem_records: usize,
        omitted_issue_groups: usize,
        log_text_omitted: bool,
        issues: Vec<MuxLogIssue>,
    },
    Missing {
        path: String,
    },
    Disabled {
        hint: String,
    },
    Unavailable {
        error: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum LogScope {
    HostUser { uid: u32 },
    Server,
}

#[derive(Debug, Serialize)]
pub(super) struct MuxLogIssue {
    pub(super) source_severity: String,
    pub(super) state: DoctorState,
    pub(super) impact: DoctorImpact,
    pub(super) summary: String,
    pub(super) occurrences: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) first_occurrence: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) last_occurrence: Option<Timestamp>,
    pub(super) samples: Vec<String>,
    pub(super) evidence_truncated: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct PresencePlugins {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) desired_build: Option<String>,
    pub(super) rows: Vec<PresencePluginRow>,
    pub(super) history: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct PresencePluginRow {
    pub(super) plugin_id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) loaded_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) build: Option<String>,
    pub(super) status: PresencePluginStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) rejected_count: Option<u64>,
    pub(super) outdated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) telemetry: Option<PresencePluginTelemetry>,
}

#[derive(Debug, Serialize)]
pub(super) struct PresencePluginTelemetry {
    pub(super) sample_count: usize,
    pub(super) first_at_ms: u64,
    pub(super) last_at_ms: u64,
    pub(super) last_seen_age_secs: u64,
    pub(super) zellij_version: Option<String>,
    pub(super) page_growth: i64,
    pub(super) byte_growth: i64,
    pub(super) commands_completed_delta: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) commands_succeeded_delta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stale_writer_rejections_delta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) topology_failures_delta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) other_failures_delta: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) last_failure: Option<PresenceCommandFailure>,
}

/// What the host said on stderr the last time a presence wake failed, and when.
/// The time is absent for a plugin loaded before the stamp shipped.
#[derive(Debug, Serialize)]
pub(super) struct PresenceCommandFailure {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) exit_code: Option<i32>,
    pub(super) detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) at_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PresencePluginStatus {
    Active,
    Rejected,
    Inactive,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum Version {
    Reported { version: String },
    Unknown,
    Unavailable { error: String },
}

#[derive(Debug, Serialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub(super) enum Capabilities {
    Zellij(Probe<ZellijCaps>),
    Tmux(Probe<TmuxCaps>),
}

#[derive(Debug, Serialize)]
pub(super) struct ZellijCaps {
    pub(super) meets_min_version: bool,
    pub(super) min_version: (u32, u32, u32),
    pub(super) kitty_graphics: ZellijKittyGraphics,
    #[serde(skip)]
    pub(super) pixel_mode: rimz::config::PixelMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ZellijKittyGraphics {
    Supported,
    Unsupported,
    NoReply,
    BelowMinimum,
    NotProbed,
}

#[derive(Debug, Serialize)]
pub(super) struct TmuxCaps {
    pub(super) meets_min_version: bool,
    pub(super) min_version: (u32, u32, u32),
    pub(super) popup_supported: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct ZellijSocket {
    pub(super) fits: bool,
    pub(super) len: usize,
    pub(super) limit: usize,
    pub(super) path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fix: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum SessionHealth {
    Ok,
    Stuck { fix: String },
    Unresponsive { fix: String },
}

/// Live sidebar sessions that share this workspace. More than one risks a
/// stale producer holding pane updates, so a non-empty `groups` is the warning.
#[derive(Debug, Serialize)]
pub(super) struct DuplicateSessions {
    pub(super) groups: Vec<SidebarGroup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) advice: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct SidebarGroup {
    pub(super) mux: MuxName,
    pub(super) session_name: String,
    pub(super) is_current: bool,
    pub(super) sidebar_count: usize,
    pub(super) pane_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub(super) enum Presence {
    Event {
        poked_secs: u64,
    },
    Poll {
        reason: String,
        expected: bool,
        #[serde(skip)]
        summary: Option<&'static str>,
        #[serde(skip)]
        fix: Option<&'static str>,
    },
    NotApplicable {
        reason: String,
    },
    Unavailable {
        error: String,
    },
}

#[derive(Debug, Serialize)]
pub(super) struct TopologyWriterHealth {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) recorded_bin: Option<RecordedRoomBin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) conflict: Option<TopologyWriterConflict>,
}

#[derive(Debug, Serialize)]
pub(super) struct RecordedRoomBin {
    pub(super) path: String,
    pub(super) exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fix: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct TopologyWriterConflict {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stale: Option<TopologyWriterId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) accepted: Option<TopologyWriterId>,
    pub(super) rejected_count: u64,
    pub(super) age_secs: u64,
    pub(super) fix: String,
}

#[derive(Debug, Serialize)]
pub(super) struct TopologyWriterId {
    pub(super) plugin_id: u32,
    pub(super) loaded_at_ms: u64,
}

/// Installed kinds using the static fallback for at least one sign-in mode.
#[derive(Debug, Serialize)]
pub(super) struct PromptCacheFallback {
    pub(super) ttl: String,
    pub(super) kinds: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct SoftCompactSkipRow {
    pub(super) kind: String,
    pub(super) reason: rimz::agents::SoftCompactSkip,
}

/// RimZ's MCP server as a detected provider's own config ships it.
#[derive(Debug, Serialize)]
pub(super) struct McpServerRow {
    pub(super) kind: String,
    /// The name the provider knows the server by.
    pub(super) name: &'static str,
    pub(super) config: PathBuf,
    /// `current`, `missing`, `drifted`, or `disabled`.
    pub(super) status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fix: Option<String>,
}

/// Estimated non-rule customization load for a detected provider with a per-turn token cap.
#[derive(Debug, Serialize)]
pub(super) struct CustomizationBudgetRow {
    pub(super) kind: String,
    pub(super) estimated_tokens: usize,
    pub(super) warn_tokens: usize,
    pub(super) limit_tokens: usize,
    pub(super) unhidden_rimz_agents: usize,
    /// `ok`, `near_limit`, or `over_limit`.
    pub(super) status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fix: Option<String>,
}

/// One adapter's RimZ-hook wiring state, with the fix to advance it.
#[derive(Debug, Serialize)]
pub(super) struct HookRow {
    pub(super) kind: String,
    pub(super) detected: bool,
    pub(super) status: HookStatus,
}

/// Named provider accounts, and the accounts the current room launches under.
#[derive(Debug, Serialize)]
pub(super) struct Accounts {
    pub(super) rows: Vec<AccountRow>,
}

#[derive(Debug, Serialize)]
pub(super) struct AccountRow {
    pub(super) kind: String,
    pub(super) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) home: Option<String>,
    /// The current room launches this kind under this account.
    pub(super) room: bool,
    pub(super) machine_default: bool,
    /// The layers this account is the default of, as `rimz accounts list` words them.
    #[serde(skip)]
    pub(super) default_for: rimz::room::Scopes,
    /// Why a room cannot launch into this account, with the fix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) problem: Option<AccountProblem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) outdated: Option<OutdatedIntegration>,
    pub(super) usage: Option<AccountUsage>,
}

#[derive(Debug, Serialize)]
pub(super) struct OutdatedIntegration {
    pub(super) files: Vec<PathBuf>,
    pub(super) fix: String,
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub(super) struct AccountProblem {
    pub(super) text: String,
    #[serde(skip)]
    pub(super) summary: String,
    #[serde(skip)]
    pub(super) fix: String,
}

impl From<String> for AccountProblem {
    fn from(text: String) -> Self {
        Self {
            summary: text.clone(),
            text,
            fix: "repair this account's configuration and hooks, then run `rimz accounts list`"
                .into(),
        }
    }
}

#[derive(Debug, Serialize)]
pub(super) struct AccountUsage {
    pub(super) read_at: Timestamp,
    pub(super) standing: AccountStanding,
    pub(super) resets_at: Option<Timestamp>,
    pub(super) agents: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AccountStanding {
    Ready,
    Spent,
    Exhausted,
}

#[derive(Debug, Serialize)]
pub(super) struct PluginRow {
    pub(super) kind: String,
    pub(super) manifest: String,
    pub(super) valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) setup_doc: Option<String>,
    pub(super) probes: Vec<PluginProbeRow>,
}

#[derive(Debug, Serialize)]
pub(super) struct PluginProbeRow {
    pub(super) name: &'static str,
    pub(super) command: String,
    pub(super) present: bool,
    pub(super) executable: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum HookStatus {
    Installed,
    InstalledUntrusted { events: Vec<String>, fix: String },
    InstalledDisabled { fix: String },
    Outdated { files: Vec<PathBuf>, fix: String },
    NotInstalled { fix: String },
    Blocked { fix: String },
    NotDetected,
    Unsupported { reason: String },
}

impl HookStatus {
    /// The short status label shared by the human report and the tests.
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::InstalledUntrusted { .. } => "installed, untrusted",
            Self::InstalledDisabled { .. } => "installed, disabled",
            Self::Outdated { .. } => "out of date",
            Self::NotInstalled { .. } => "not installed",
            Self::Blocked { .. } => "blocked",
            Self::NotDetected => "not detected",
            Self::Unsupported { .. } => "unsupported",
        }
    }
}

/// Loop tasks from config plus transient state, their room and timer coverage,
/// and the live clock tasks left without a scheduler.
#[derive(Debug, Serialize)]
pub(super) struct LoopTasks {
    pub(super) throttle_holds: Vec<rimz::harness::throttle::DiagnosticHold>,
    pub(super) tasks: Vec<LoopTaskRow>,
    pub(super) timer: LoopTimer,
    pub(super) unscheduled: Vec<String>,
    /// Why the machine's loop task record does not read: no task fires until it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) record_error: Option<RecordError>,
}

#[derive(Debug, Serialize)]
pub(super) struct RecordError {
    pub(super) error: String,
    pub(super) fix: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum LoopTimer {
    NotInstalled,
    Installed { backend: &'static str, active: bool },
    Unavailable { error: String },
}

#[derive(Debug, Serialize)]
pub(super) struct LoopTaskRow {
    pub(super) name: String,
    pub(super) spec: String,
    pub(super) when: String,
    pub(super) root: String,
    pub(super) valid: bool,
    pub(super) room_open: bool,
    pub(super) holds_worktrees: Vec<HeldWorktree>,
    #[serde(skip)]
    pub(super) fix: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub(super) struct HeldWorktree {
    pub(super) path: std::path::PathBuf,
    #[serde(skip)]
    pub(super) name: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum RemoteControl {
    Unavailable {
        error: String,
        #[serde(skip)]
        diagnosis: Option<rimz::config::ConfigFileDiagnosis>,
    },
    Off,
    On {
        agents: Vec<RemoteAgent>,
        /// Fixable installed-agent blockers; room start warns and skips the host.
        refusals: Vec<String>,
        /// Enabled hosts whose agent is not installed — `rimz start` skips them.
        skipped: Vec<String>,
        /// Provider daemon findings that have no effect on `rimz start`.
        advisories: Vec<String>,
    },
}

#[derive(Debug, Serialize)]
pub(super) struct RemoteAgent {
    pub(super) kind: &'static str,
    pub(super) detail: String,
    pub(super) ready: bool,
    /// The problem and fixes for a host skipped at room birth.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) blocker: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct Storage {
    pub(super) total_bytes: u64,
    pub(super) roots: Vec<StorageRootView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) room: Option<StorageRoomView>,
}

#[derive(Debug, Serialize)]
pub(super) struct StorageRootView {
    pub(super) label: &'static str,
    pub(super) path: String,
    pub(super) bytes: u64,
    pub(super) present: bool,
}

#[derive(Debug, Serialize)]
pub(super) struct StorageRoomView {
    pub(super) path: String,
    pub(super) present: bool,
    pub(super) entries: u64,
    pub(super) bytes: u64,
    pub(super) folders: Vec<StorageFolderView>,
}

#[derive(Debug, Serialize)]
pub(super) struct StorageFolderView {
    pub(super) name: &'static str,
    pub(super) path: String,
    pub(super) present: bool,
    pub(super) entries: u64,
    pub(super) bytes: u64,
    pub(super) never_swept: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) largest: Option<StorageLargestView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fix: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct StorageLargestView {
    pub(super) name: String,
    pub(super) entries: u64,
}

#[derive(Debug, Serialize)]
pub(super) struct Protocols {
    pub(super) event: &'static str,
    pub(super) sidebar: &'static str,
    pub(super) warnings: Vec<ProtocolWarning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) build_drift: Option<BuildDrift>,
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub(super) struct ProtocolWarning {
    pub(super) text: String,
    #[serde(skip)]
    pub(super) detail: Option<String>,
    #[serde(skip)]
    pub(super) fix: &'static str,
}

/// More than one rimz build is writing this workspace: the distinct builds seen
/// among fresh sidebar heartbeats plus the binary that produced this report.
#[derive(Debug, Serialize)]
pub(super) struct BuildDrift {
    pub(super) writers: Vec<BuildWriter>,
}

#[derive(Debug, Serialize)]
pub(super) struct BuildWriter {
    pub(super) build: String,
    /// This is the build id of the binary running `rimz doctor`.
    pub(super) is_running: bool,
    pub(super) sidebar_count: usize,
    pub(super) pane_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct WorkflowDefinitionError {
    pub(super) path: String,
    pub(super) message: String,
}

#[derive(Debug)]
pub(super) struct ProjectDefinitionError {
    pub(super) path: Option<String>,
    pub(super) detail: String,
}

impl Serialize for ProjectDefinitionError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.detail)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct TrustItem {
    pub(super) id: String,
    pub(super) kind: ItemKind,
    pub(super) name: String,
    pub(super) state: ItemState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) granted_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct Trust {
    #[serde(default)]
    pub(super) items: Vec<TrustItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) granted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) definitions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) definition_errors: Vec<ProjectDefinitionError>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) workflow_definition_errors: Vec<WorkflowDefinitionError>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) unread_keys: Vec<rimz::config::ProjectKeyNotice>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(super) extra_unreadable_count: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum AgentRollup {
    Unavailable {
        error: String,
    },
    None,
    Observed {
        counts: AgentCounts,
        rows: Vec<AgentRow>,
    },
}

#[derive(Debug, Serialize)]
pub(super) struct AgentRow {
    pub(super) kind: String,
    pub(super) agent_id: String,
    pub(super) branch: Option<String>,
    pub(super) status: AgentStatus,
    pub(super) phase: rimz::agents::TurnPhase,
    pub(super) last_seen: Timestamp,
    pub(super) handle: String,
    pub(super) account: rimz::ids::LoginKey,
    pub(super) turn_error: Option<String>,
    pub(super) attributed_to_account: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) compaction_lowered: Option<CompactionLowered>,
    /// A live Claude session the RimZ mod never checked in for.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) mod_missing: bool,
    /// Each signal a checked-in Claude session's mod never sent across a turn
    /// the row finished since.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) mod_signals_missing: Vec<ModSignal>,
    /// The provider policy that keeps the RimZ mod from this live session's
    /// login, shown in place of `mod_missing` and `mod_signals_missing`.
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_mod_blocker"
    )]
    pub(super) mod_blocked: Option<rimz::agents::ModBlocker>,
    #[serde(skip)]
    pub(super) restartable: bool,
    #[serde(skip)]
    pub(super) historical: bool,
    /// The agent's name, paired with `handle` where a line names the agent in prose.
    #[serde(skip)]
    pub(super) name: Option<String>,
}

/// `{"key", "file", "disables_hooks"}`, the policy as `rimz doctor --json`
/// names it.
fn serialize_mod_blocker<S: serde::Serializer>(
    blocker: &Option<rimz::agents::ModBlocker>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeStruct;
    let Some(blocker) = blocker else {
        return serializer.serialize_none();
    };
    let mut policy = serializer.serialize_struct("ModBlocker", 3)?;
    policy.serialize_field("key", blocker.key)?;
    policy.serialize_field("file", &blocker.file)?;
    policy.serialize_field("disables_hooks", &blocker.disables_hooks)?;
    policy.end()
}

/// A signal the RimZ mod owes each Claude session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ModSignal {
    /// A report whose usage carried a context window.
    Readings,
    /// A tool-call or turn-end report whose transcript the scan read.
    TurnReport,
}

#[derive(Debug, Serialize)]
pub(super) struct CompactionLowered {
    pub(super) configured: u64,
    pub(super) effective: u64,
    pub(super) model: String,
    pub(super) raw_window: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_window: Option<u64>,
    #[serde(skip)]
    pub(super) fix: String,
}

#[derive(Debug, Default, Serialize)]
pub(super) struct AgentCounts {
    pub(super) running: usize,
    pub(super) waiting: usize,
    pub(super) idle: usize,
    pub(super) success: usize,
    pub(super) failed: usize,
    pub(super) paused: usize,
    pub(super) sleeping: usize,
}

impl AgentCounts {
    pub(super) fn add(&mut self, status: AgentStatus) {
        match status {
            AgentStatus::Running => self.running += 1,
            AgentStatus::Waiting => self.waiting += 1,
            AgentStatus::Idle => self.idle += 1,
            AgentStatus::Success => self.success += 1,
            AgentStatus::Failed => self.failed += 1,
            AgentStatus::Paused => self.paused += 1,
            AgentStatus::Sleeping => self.sleeping += 1,
        }
    }

    pub(super) fn total(&self) -> usize {
        self.running
            + self.waiting
            + self.idle
            + self.success
            + self.failed
            + self.paused
            + self.sleeping
    }
}

#[derive(Debug, Serialize)]
pub(super) struct Messages {
    pub(super) open: OpenCounts,
    pub(super) stuck: Vec<MessageProblemRow>,
    pub(super) recent_failures: Vec<MessageProblemRow>,
    pub(super) failure_counts: std::collections::BTreeMap<String, usize>,
}

#[derive(Debug, Default, Serialize)]
pub(super) struct OpenCounts {
    pub(super) queued: usize,
    pub(super) claimed: usize,
    pub(super) sent: usize,
}

impl OpenCounts {
    pub(super) fn total(&self) -> usize {
        self.queued + self.claimed + self.sent
    }
}

#[derive(Debug, Serialize)]
pub(super) struct MessageProblemRow {
    pub(super) message_id: String,
    pub(super) status: String,
    pub(super) target: String,
    pub(super) at: Timestamp,
    pub(super) problem: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum Diagnostics {
    Unavailable,
    Ready {
        path: String,
        incidents: Vec<DiagIncident>,
        omitted_investigate: usize,
        omitted_settled: usize,
        settled_counts: std::collections::BTreeMap<String, usize>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DoctorState {
    Investigate,
    Contained,
    Recovered,
    Expected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DoctorImpact {
    Alarm,
    Warn,
    Info,
}

#[derive(Debug, Serialize)]
pub(super) struct DiagIncident {
    pub(super) kind: String,
    pub(super) source_severity: DiagSeverity,
    pub(super) state: DoctorState,
    pub(super) impact: DoctorImpact,
    pub(super) first_at_ms: u64,
    pub(super) last_at_ms: u64,
    pub(super) record_count: usize,
    pub(super) distinct_observer_count: usize,
    pub(super) observer_ids: Vec<String>,
    pub(super) sink_suppressed: u64,
    pub(super) dropped_messages: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) drain_lag: Option<DrainLag>,
    pub(super) summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) build: Option<String>,
    pub(super) stale_build: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) evidence_refs: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct DrainLag {
    pub(super) worst_lag_ms: u64,
    pub(super) peak_pending_bytes: u64,
}
