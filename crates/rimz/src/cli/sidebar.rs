//! `rimz sidebar` — navigate cards, inspect, serve, and repair the sidebar fleet.
//!
//! Snapshot inspection and one-shot frame rendering are thin delegates over the
//! library data plane. Snapshot resolves workspace/session/mux and calls
//! `produce_snapshot_with_refresh` (or the in-process consumer read for
//! `--no-produce`); frame prefers an already-published consumer frame and falls
//! back to the same producer path. The CLI owns argv, fallback intent, and
//! stdout alone. The room host produces in process on its fetch worker, so
//! these arms serve inspection and scripting.
//!
//! Card commands reduce navigation in the host's view. The CLI alone closes
//! panes, resumes agents, and maintains the runtime closed-card undo list.

use std::io::Write;

use anyhow::{Context, Result, anyhow, bail};
use clap::{ArgAction, Args, Subcommand, ValueEnum};

use super::{GlobalFlags, current_channel};
use crate::cli::render;
use rimz::ids::{AgentKind, AgentSessionId, MuxName, PaneId, WorkspaceId};
use rimz::sidebar::consumer::{PublishedSnapshotReader, RollupCursor, published_frame_exists};
use rimz::sidebar::notify::{Notification, NotificationAgent, NotificationKind};
use rimz::sidebar::presence::{
    ZellijPluginTelemetry, ZellijWake, ZellijWakeOutcome, ZellijWakeReason, ingest_zellij_wake,
};
use rimz::sidebar::produce::{InspectOptions, pane_fixture_active, produce_snapshot_with_refresh};
use rimz::store::snapshot::{SidebarRow, SidebarSnapshot};
use rimz::wakeup::events::SidebarEvent;
use rimz::workspace::{WorkspaceResolver, record};
use rimz::{RuntimePaths, StatePaths};

mod cards;

#[derive(Debug, Args)]
pub struct SidebarArgs {
    #[command(subcommand)]
    command: SidebarSubcmd,
}

#[derive(Debug, Subcommand)]
enum SidebarSubcmd {
    /// Focus the next or previous visible card, wrapping at the ends.
    Walk {
        #[arg(value_enum)]
        direction: WalkDirection,
        /// Jump to the first card of the next or previous worktree group.
        #[arg(long)]
        worktree: bool,
        #[arg(long)]
        session_name: Option<String>,
    },
    /// Focus a room-wide card slot, numbered by pane birth.
    Slot {
        #[arg(value_parser = clap::value_parser!(u8).range(1..=9))]
        n: u8,
        #[arg(long)]
        session_name: Option<String>,
    },
    /// Return to this view's previous card.
    Last {
        #[arg(long)]
        session_name: Option<String>,
    },
    /// Show cards waiting for you or reporting a failure.
    Filter {
        #[arg(value_enum)]
        filter: CardFilter,
        #[arg(long)]
        toggle: bool,
        #[arg(long)]
        session_name: Option<String>,
    },
    /// Close the highlighted card's pane, stopping an agent's children first, and with it the tab
    /// when it is the tab's last working pane and the session has another tab.
    Close {
        /// Close the card that owns this pane instead of the highlighted one; a sidebar pane,
        /// or a pane in the dashboard or rimzd tab, closes nothing.
        #[arg(long)]
        pane: Option<PaneId>,
        /// Close every card in the tab of `--from-pane` (or the focused tab when omitted)
        /// instead, and with them the tab.
        #[arg(long, conflicts_with = "pane")]
        tab: bool,
        /// Close the card that owns the pane a key was pressed in (or, with `--tab`, that
        /// pane's tab); a sidebar pane, or a pane in the dashboard or rimzd tab, closes nothing.
        #[arg(long, conflicts_with = "pane")]
        from_pane: Option<PaneId>,
        #[arg(long)]
        session_name: Option<String>,
    },
    /// Reopen the most recently closed agent card in a new tab.
    Reopen {
        #[arg(long)]
        session_name: Option<String>,
    },
    /// Render a one-shot room snapshot.
    Snapshot {
        #[arg(long)]
        workspace_id: Option<String>,
        #[arg(long)]
        mux: Option<MuxName>,
        #[arg(long)]
        session_name: Option<String>,
        #[arg(long)]
        exclude_pane_id: Option<String>,
        /// Require a pane cache produced at or after this Unix millisecond.
        #[arg(long, hide = true)]
        min_pane_cache_ms: Option<u64>,
        #[arg(long)]
        json: bool,
        /// Render read-only from the published cache: never fork `list-panes` or git.
        #[arg(long)]
        no_produce: bool,
    },
    /// Render the live sidebar snapshot once without capturing a mux pane.
    Frame {
        #[arg(long)]
        workspace_id: Option<String>,
        #[arg(long)]
        mux: Option<MuxName>,
        #[arg(long)]
        session_name: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
        width: Option<u16>,
        #[arg(
            long,
            conflicts_with = "expand",
            value_parser = clap::value_parser!(u16).range(1..)
        )]
        height: Option<u16>,
        /// Every card expanded, every group un-truncated; the frame grows to fit.
        #[arg(long)]
        expand: bool,
        /// Print only this section's rows of the full-size frame.
        #[arg(long)]
        section: Option<String>,
    },
    /// Run the terminal sidebar renderer.
    Serve {
        #[arg(long)]
        workspace_id: Option<String>,
        #[arg(long)]
        mux: Option<MuxName>,
        #[arg(long)]
        session_name: Option<String>,
        #[arg(long, default_value_t = 1)]
        tick_seconds: u64,
        #[arg(long)]
        refresh_ms: Option<u16>,
    },
    /// Paint every sidebar pane of one mux session from one detached process.
    /// Hidden: a pane's `serve` supervisor starts it and hands it the pane.
    #[command(hide = true)]
    Host {
        #[arg(long)]
        workspace_id: WorkspaceId,
        #[arg(long)]
        mux: MuxName,
        #[arg(long)]
        session_name: String,
    },
    /// Repair missing, duplicate, wedged, or mis-docked sidebar panes, and reopen
    /// closed dashboard or daemons tabs, without publishing a new build.
    Repair,
    /// Play scripted scenarios through the sidebar loop, or validate with --check.
    #[cfg(feature = "testkit")]
    #[command(hide = true, group(clap::ArgGroup::new("headless").args(["at", "frames"])))]
    Play {
        #[arg(long, conflicts_with_all = ["at", "frames", "motion", "ansi", "section", "height", "width", "theme_mode", "theme_scheme", "pixel"])]
        check: bool,
        #[arg(long, conflicts_with = "frames", value_parser = rimz::sidebar::scenario::parse_duration)]
        at: Option<std::time::Duration>,
        #[arg(long)]
        frames: Option<std::path::PathBuf>,
        #[arg(long, requires = "frames", value_parser = parse_motion)]
        motion: Option<std::ops::Range<std::time::Duration>>,
        #[arg(long, requires = "at")]
        ansi: bool,
        #[arg(long, requires = "at")]
        section: Option<String>,
        #[arg(long, requires = "headless", value_parser = clap::value_parser!(u16).range(1..))]
        height: Option<u16>,
        #[arg(long, requires = "headless", value_parser = clap::value_parser!(u16).range(1..))]
        width: Option<u16>,
        #[arg(long, requires = "headless", value_parser = play_theme_mode_parser())]
        theme_mode: Option<rimz::config::ThemeMode>,
        #[arg(long, requires = "headless")]
        theme_scheme: Option<String>,
        #[arg(long, requires = "headless", value_parser = play_pixel_mode_parser())]
        pixel: Option<rimz::config::PixelMode>,
        files: Vec<std::path::PathBuf>,
    },
    /// List live sidebar renderers.
    #[cfg(feature = "testkit")]
    #[command(hide = true)]
    Renderers {
        #[arg(long)]
        json: bool,
    },
    /// Click a sidebar at 0-based cells of the captured frame. Use a fresh capture for the row:
    /// selecting a row expands it and shifts every row below it.
    #[cfg(feature = "testkit")]
    #[command(hide = true)]
    Click { pane_id: PaneId, col: u16, row: u16 },
    /// Presence poke from the Zellij presence plugin: refresh the liveness
    /// stamp and wake the sidebar fleet through either an exact-cache shortcut
    /// or a producer refetch. Hidden — plugin infrastructure, not a human verb.
    #[command(hide = true)]
    Wake(Box<WakeArgs>),
    /// Focus the session's sidebar pane — the global focus-key target. With
    /// `--toggle`, return to the last working pane when already on the sidebar.
    /// The tmux keybind passes `--session-name` (resolved per keypress); a bare
    /// invocation resolves the room from the cwd. Hidden — the keybind and
    /// scripts call it.
    #[command(hide = true)]
    Focus {
        #[arg(long)]
        session_name: Option<String>,
        #[arg(long)]
        toggle: bool,
    },
    /// Split the work pane behind the sidebar `--from-pane` names, where a split
    /// key pressed on the sidebar lands. Hidden — the keybinds call it.
    #[command(hide = true)]
    Split {
        #[arg(value_enum)]
        direction: SplitSide,
        #[arg(long)]
        from_pane: PaneId,
        #[arg(long)]
        session_name: String,
    },
    /// Append renderer-owned focus-repair evidence. Hidden — detached helper
    /// infrastructure, not a human verb.
    #[command(hide = true)]
    RecordFocusRepair {
        #[arg(long)]
        record_json: String,
    },
    /// Exercise sidebar notification delivery. Hidden — test/API machinery.
    #[command(hide = true)]
    NotifyTest {
        target: String,
        #[arg(long)]
        worktree: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long, default_value = "waiting")]
        kind: String,
        #[arg(long)]
        force_bell: bool,
        #[arg(long)]
        no_command: bool,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum WalkDirection {
    Next,
    Prev,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SplitSide {
    Right,
    Down,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum CardFilter {
    NeedsYou,
}

#[derive(Debug, Args)]
struct WakeArgs {
    #[arg(long)]
    workspace_id: Option<String>,
    #[arg(long, value_enum)]
    reason: WakeReason,
    #[arg(long, required_if_eq_any([("reason", "input"), ("reason", "mode")]))]
    session_name: Option<String>,
    #[arg(long, hide = true, required_if_eq_any([("reason", "input"), ("reason", "mode")]))]
    client_id: Option<u32>,
    #[arg(long, hide = true, required_if_eq("reason", "input"))]
    last_input_ms: Option<u64>,
    #[arg(long, hide = true, required_if_eq("reason", "mode"))]
    mode: Option<String>,
    #[arg(long, hide = true, required_if_eq("reason", "mode"))]
    at_ms: Option<u64>,
    #[arg(long)]
    pane_id: Option<String>,
    #[arg(long, hide = true)]
    active_tab: Option<u64>,
    #[arg(long, hide = true)]
    focus_generation: Option<u64>,
    #[arg(long, hide = true)]
    focus_clients: Option<String>,
    #[arg(long = "command-arg", hide = true)]
    _command_args: Vec<String>,
    #[arg(long = "focused-pane-id", hide = true)]
    _focused_pane_ids: Vec<String>,
    #[arg(long = "unfocused-pane-id", hide = true)]
    _unfocused_pane_ids: Vec<String>,
    #[arg(
        long = "topology",
        hide = true,
        action = ArgAction::Append,
        allow_hyphen_values = true
    )]
    topology: Vec<String>,
    #[arg(long, hide = true, value_parser = parse_plugin_telemetry)]
    plugin_telemetry: Option<ZellijPluginTelemetry>,
    // Compatibility bridge: remove after no supported vendored or shared
    // presence-plugin artifact emits the split telemetry flags.
    #[arg(long, hide = true)]
    plugin_mem_pages: Option<u64>,
    #[arg(long, hide = true)]
    plugin_id: Option<u32>,
    #[arg(long, hide = true)]
    plugin_build: Option<String>,
    #[arg(long, hide = true)]
    plugin_loaded_at_ms: Option<u64>,
    #[arg(long, hide = true)]
    plugin_uptime_ms: Option<u64>,
    #[arg(long, hide = true)]
    plugin_commands: Option<u64>,
    #[arg(long, hide = true)]
    plugin_commands_succeeded: Option<u64>,
    /// Accepted so a lagging plugin's wake still parses; the value is
    /// `completed - succeeded`, which the host derives when it needs it.
    #[arg(long = "plugin-commands-failed", hide = true)]
    _plugin_commands_failed: Option<u64>,
    #[arg(long, hide = true)]
    plugin_stale_writer_rejections: Option<u64>,
    #[arg(long, hide = true)]
    plugin_topology_failures: Option<u64>,
    #[arg(long, hide = true)]
    plugin_other_failures: Option<u64>,
    #[arg(long, hide = true)]
    plugin_zellij_version: Option<String>,
}

fn parse_plugin_telemetry(raw: &str) -> std::result::Result<ZellijPluginTelemetry, String> {
    serde_json::from_str(raw).map_err(|err| format!("invalid plugin telemetry JSON: {err}"))
}

impl WakeArgs {
    fn telemetry(&self) -> Option<ZellijPluginTelemetry> {
        if let Some(telemetry) = &self.plugin_telemetry {
            return Some(telemetry.clone());
        }
        self.plugin_mem_pages.map(|pages| ZellijPluginTelemetry {
            plugin_id: self.plugin_id,
            build: self.plugin_build.clone(),
            loaded_at_ms: self.plugin_loaded_at_ms.unwrap_or_default(),
            pages,
            uptime_ms: self.plugin_uptime_ms.unwrap_or_default(),
            commands: self.plugin_commands.unwrap_or_default(),
            commands_succeeded: self.plugin_commands_succeeded,
            stale_writer_rejections: self.plugin_stale_writer_rejections,
            topology_failures: self.plugin_topology_failures,
            other_failures: self.plugin_other_failures,
            zellij_version: self.plugin_zellij_version.clone(),
            // Split-flag builds predate failure evidence and never send one.
            last_failure: None,
        })
    }
}

/// Why a presence poke fired. Topology reasons refresh the liveness stamp;
/// `alive` is the plugin's keepalive — stamp-only — so an idle-but-healthy
/// channel stays distinguishable from a dead one.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum WakeReason {
    Input,
    Mode,
    PanesChanged,
    PaneOpened,
    PaneClosed,
    FocusStranded,
    SwitchSettled,
    CommandChanged,
    FocusChanged,
    Alive,
}

impl WakeReason {
    fn into_wake_reason(
        self,
        client_id: Option<u32>,
        last_input_ms: Option<u64>,
        mode: Option<String>,
        at_ms: Option<u64>,
    ) -> Result<ZellijWakeReason> {
        Ok(match self {
            WakeReason::Input => ZellijWakeReason::Input {
                client_id: client_id.context("input wake requires --client-id")?,
                last_input_ms: last_input_ms.context("input wake requires --last-input-ms")?,
            },
            WakeReason::Mode => ZellijWakeReason::Mode {
                client_id: client_id.context("mode wake requires --client-id")?,
                mode: mode.context("mode wake requires --mode")?,
                at_ms: at_ms.context("mode wake requires --at-ms")?,
            },
            WakeReason::PanesChanged
            | WakeReason::PaneOpened
            | WakeReason::PaneClosed
            | WakeReason::CommandChanged
            | WakeReason::FocusChanged => ZellijWakeReason::Announced,
            WakeReason::FocusStranded => ZellijWakeReason::FocusStranded,
            WakeReason::SwitchSettled => ZellijWakeReason::SwitchSettled,
            WakeReason::Alive => ZellijWakeReason::Alive,
        })
    }
}

#[derive(serde::Deserialize)]
struct ZellijFocusClientWire {
    client_id: u32,
    pane_id: ZellijFocusPaneWire,
}

#[derive(serde::Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
enum ZellijFocusPaneWire {
    Terminal(u64),
    Plugin(u64),
}

fn parse_zellij_focus_clients(raw: &str) -> Vec<rimz::pane::ClientPaneView> {
    let Ok(mut clients) = serde_json::from_str::<Vec<ZellijFocusClientWire>>(raw) else {
        tracing::debug!("presence poke: focus client evidence parse failed");
        return Vec::new();
    };
    let mut projected = clients
        .drain(..)
        .map(|client| rimz::pane::ClientPaneView {
            client_id: rimz::ids::MuxClientId::Zellij(client.client_id),
            pane_id: match client.pane_id {
                ZellijFocusPaneWire::Terminal(id) => {
                    PaneId::from_parts(MuxName::Zellij, format!("terminal_{id}"))
                }
                ZellijFocusPaneWire::Plugin(id) => {
                    PaneId::from_parts(MuxName::Zellij, format!("plugin_{id}"))
                }
            },
        })
        .collect::<Vec<_>>();
    projected.sort();
    projected.dedup();
    projected
}

impl SidebarArgs {
    /// The low-cardinality command label for the Sentry command scope.
    pub(crate) fn command_label(&self) -> &'static str {
        match &self.command {
            SidebarSubcmd::Walk { .. } => "sidebar walk",
            SidebarSubcmd::Slot { .. } => "sidebar slot",
            SidebarSubcmd::Last { .. } => "sidebar last",
            SidebarSubcmd::Filter { .. } => "sidebar filter",
            SidebarSubcmd::Close { .. } => "sidebar close",
            SidebarSubcmd::Reopen { .. } => "sidebar reopen",
            SidebarSubcmd::Snapshot { .. } => "sidebar snapshot",
            SidebarSubcmd::Frame { .. } => "sidebar frame",
            SidebarSubcmd::Serve { .. } => "sidebar serve",
            SidebarSubcmd::Host { .. } => "sidebar host",
            SidebarSubcmd::Repair => "sidebar repair",
            #[cfg(feature = "testkit")]
            SidebarSubcmd::Play { .. } => "sidebar play",
            #[cfg(feature = "testkit")]
            SidebarSubcmd::Renderers { .. } => "sidebar renderers",
            #[cfg(feature = "testkit")]
            SidebarSubcmd::Click { .. } => "sidebar click",
            SidebarSubcmd::Wake { .. } => "sidebar wake",
            SidebarSubcmd::Focus { .. } => "sidebar focus",
            SidebarSubcmd::Split { .. } => "sidebar split",
            SidebarSubcmd::RecordFocusRepair { .. } => "sidebar record-focus-repair",
            SidebarSubcmd::NotifyTest { .. } => "sidebar notify-test",
        }
    }
}

pub fn run(args: SidebarArgs, globals: &GlobalFlags) -> Result<()> {
    use rimz::sidebar_pane::{CardDirection, CardRequest};

    match args.command {
        SidebarSubcmd::Walk {
            direction,
            worktree,
            session_name,
        } => cards::request(
            globals,
            session_name,
            CardRequest::Walk {
                direction: match direction {
                    WalkDirection::Next => CardDirection::Next,
                    WalkDirection::Prev => CardDirection::Prev,
                },
                worktree,
            },
        ),
        SidebarSubcmd::Slot { n, session_name } => {
            cards::request(globals, session_name, CardRequest::Slot { n })
        }
        SidebarSubcmd::Last { session_name } => {
            cards::request(globals, session_name, CardRequest::Last)
        }
        SidebarSubcmd::Filter {
            filter: CardFilter::NeedsYou,
            toggle,
            session_name,
        } => cards::request(
            globals,
            session_name,
            CardRequest::FilterNeedsYou { toggle },
        ),
        SidebarSubcmd::Close {
            tab: true,
            from_pane,
            session_name,
            ..
        } => cards::close_tab(globals, session_name, from_pane),
        SidebarSubcmd::Close {
            pane: Some(pane),
            session_name,
            ..
        }
        | SidebarSubcmd::Close {
            from_pane: Some(pane),
            session_name,
            ..
        } => cards::close_from_pane(globals, session_name, pane),
        SidebarSubcmd::Close { session_name, .. } => {
            cards::request(globals, session_name, CardRequest::CloseTarget {})
        }
        SidebarSubcmd::Reopen { session_name } => cards::reopen(globals, session_name),
        SidebarSubcmd::Snapshot {
            workspace_id,
            mux,
            session_name,
            exclude_pane_id,
            min_pane_cache_ms,
            json,
            no_produce,
        } => snapshot(
            globals,
            SnapshotCommand {
                workspace_id,
                mux,
                session_name,
                exclude_pane_id,
                min_pane_cache_ms,
                json,
                no_produce,
            },
        ),
        SidebarSubcmd::Frame {
            workspace_id,
            mux,
            session_name,
            width,
            height,
            expand,
            section,
        } => frame(
            globals,
            FrameCommand {
                workspace_id,
                mux,
                session_name,
                width,
                height,
                expand,
                section,
            },
        ),
        SidebarSubcmd::Serve {
            workspace_id,
            mux,
            session_name,
            tick_seconds,
            refresh_ms,
        } => serve(
            globals,
            workspace_id,
            mux,
            session_name,
            tick_seconds,
            refresh_ms,
        ),
        SidebarSubcmd::Host {
            workspace_id,
            mux,
            session_name,
        } => host(workspace_id, mux, session_name),
        SidebarSubcmd::Repair => repair(globals),
        #[cfg(feature = "testkit")]
        SidebarSubcmd::Play {
            check,
            at,
            frames,
            motion,
            ansi,
            section,
            height,
            width,
            theme_mode,
            theme_scheme,
            pixel,
            files,
        } => play(
            check,
            files,
            rimz::sidebar_pane::app::PlayOptions {
                at,
                frames,
                motion,
                ansi,
                section,
                height,
                width,
                theme_mode,
                theme_scheme,
                pixel,
            },
        ),
        #[cfg(feature = "testkit")]
        SidebarSubcmd::Renderers { json } => renderers(globals, json),
        #[cfg(feature = "testkit")]
        SidebarSubcmd::Click { pane_id, col, row } => click(globals, pane_id, col, row),
        SidebarSubcmd::Wake(args) => {
            let telemetry = args.telemetry();
            let WakeArgs {
                workspace_id,
                reason,
                session_name,
                client_id,
                last_input_ms,
                mode,
                at_ms,
                pane_id,
                active_tab,
                focus_generation,
                focus_clients,
                _command_args: _,
                _focused_pane_ids: _,
                _unfocused_pane_ids: _,
                topology,
                plugin_telemetry: _,
                plugin_mem_pages: _,
                plugin_id: _,
                plugin_build: _,
                plugin_loaded_at_ms: _,
                plugin_uptime_ms: _,
                plugin_commands: _,
                plugin_commands_succeeded: _,
                _plugin_commands_failed: _,
                plugin_stale_writer_rejections: _,
                plugin_topology_failures: _,
                plugin_other_failures: _,
                plugin_zellij_version: _,
            } = *args;
            wake(
                globals,
                workspace_id,
                ZellijWake {
                    reason: reason.into_wake_reason(client_id, last_input_ms, mode, at_ms)?,
                    session_name,
                    pane_id: pane_id.map(|raw| PaneId::from_parts(MuxName::Zellij, raw)),
                    active_tab,
                    focus_generation,
                    focus_clients: focus_clients
                        .as_deref()
                        .map(parse_zellij_focus_clients)
                        .unwrap_or_default(),
                    topology: (!topology.is_empty()).then(|| topology.concat()).and_then(|raw| {
                        match serde_json::from_str(&raw) {
                            Ok(cache) => Some(cache),
                            Err(err) => {
                                tracing::debug!(error = %err, "presence poke: topology payload parse failed");
                                None
                            }
                        }
                    }),
                    telemetry,
                },
            )
        }
        SidebarSubcmd::Focus {
            session_name,
            toggle,
        } => focus(globals, session_name, toggle),
        SidebarSubcmd::Split {
            direction,
            from_pane,
            session_name,
        } => split(globals, direction, &from_pane, &session_name),
        SidebarSubcmd::RecordFocusRepair { record_json } => {
            rimz::diag::focus_repair::append_raw(&record_json)
                .context("parsing focus-repair diagnostic record")?;
            Ok(())
        }
        SidebarSubcmd::NotifyTest {
            target,
            worktree,
            title,
            body,
            kind,
            force_bell,
            no_command,
        } => notify_test(
            globals,
            NotifyTestCommand {
                target,
                worktree,
                title,
                body,
                kind,
                force_bell,
                no_command,
            },
        ),
    }
}

#[cfg(feature = "testkit")]
fn play_theme_mode_parser() -> impl clap::builder::TypedValueParser<Value = rimz::config::ThemeMode>
{
    use clap::builder::TypedValueParser;
    use rimz::config::ThemeMode;

    clap::builder::PossibleValuesParser::new(["auto", "truecolor", "256"]).map(|mode| {
        match mode.as_str() {
            "truecolor" => ThemeMode::Truecolor,
            "256" => ThemeMode::Indexed,
            _ => ThemeMode::Auto,
        }
    })
}

#[cfg(feature = "testkit")]
fn play_pixel_mode_parser() -> impl clap::builder::TypedValueParser<Value = rimz::config::PixelMode>
{
    use clap::builder::TypedValueParser;
    use rimz::config::PixelMode;

    clap::builder::PossibleValuesParser::new(["auto", "off"]).map(|mode| match mode.as_str() {
        "auto" => PixelMode::Auto,
        _ => PixelMode::Off,
    })
}

#[cfg(feature = "testkit")]
fn parse_motion(raw: &str) -> std::result::Result<std::ops::Range<std::time::Duration>, String> {
    let (start, end) = raw
        .split_once("..")
        .ok_or("--motion needs a range such as 6s..9s")?;
    let range = rimz::sidebar::scenario::parse_duration(start).map_err(|error| error.to_string())?
        ..rimz::sidebar::scenario::parse_duration(end).map_err(|error| error.to_string())?;
    if range.start > range.end {
        return Err("--motion range must not decrease".into());
    }
    Ok(range)
}

#[cfg(feature = "testkit")]
fn play(
    check: bool,
    files: Vec<std::path::PathBuf>,
    options: rimz::sidebar_pane::app::PlayOptions,
) -> Result<()> {
    if files.is_empty() {
        return Err(super::usage::UsageError::new(
            "`rimz sidebar play` needs scenario files; see crates/rimz/scenarios/".to_owned(),
        )
        .into());
    }
    if !check {
        if options.ansi && files.len() != 1 {
            bail!("--ansi needs exactly one scenario file");
        }
        return rimz::sidebar_pane::app::play(&files, options).map_err(Into::into);
    }
    let mut failed = false;
    let mut out = render::out();
    let mut err = std::io::stderr().lock();
    for path in files {
        let result = std::fs::read_to_string(&path)
            .map_err(anyhow::Error::from)
            .and_then(|source| {
                let name = path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .unwrap_or("scenario");
                rimz::sidebar::scenario::check(name, &source).map_err(Into::into)
            });
        match result {
            Ok(summary) => writeln!(out, "ok {}: {summary}", path.display())?,
            Err(error) => {
                writeln!(err, "{}: {error}", path.display())?;
                failed = true;
            }
        }
    }
    if failed {
        bail!("scenario validation failed");
    }
    Ok(())
}

/// Run the independent structural pass without publishing a new build.
pub(crate) fn repair(_globals: &GlobalFlags) -> Result<()> {
    let outcome = rimz::reload::repair_user_sidebars();
    repair_report(&mut render::out(), &outcome.repair_totals())
}

fn repair_report(out: &mut impl Write, outcome: &rimz::reload::ReloadOutcome) -> Result<()> {
    let n = |count: usize, noun: &str| {
        let value = if count == 1 {
            format!("1 {noun}")
        } else if noun.ends_with("process") {
            format!("{count} {noun}es")
        } else {
            format!("{count} {noun}s")
        };
        render::paint(render::palette::accent(), &value)
    };
    if outcome.sessions == 0 {
        writeln!(out, "No running sidebars to repair.")?;
        return Ok(());
    }
    if outcome.presence_dead > 0 {
        writeln!(
            out,
            "Presence plugin silent or stale in {}; repair ran from Zellij's live pane list. Run `rimz doctor`; reattach or restart the session to reload the plugin.",
            n(outcome.presence_dead, "session"),
        )?;
    }
    if outcome.recovered > 0 {
        writeln!(
            out,
            "Recovered {} in place.",
            n(outcome.recovered, "sidebar")
        )?;
    }
    if outcome.closed > 0 {
        writeln!(
            out,
            "Closed {}.",
            n(outcome.closed, "duplicate or unresponsive sidebar"),
        )?;
    }
    if outcome.redocked > 0 {
        writeln!(out, "Repaired {} geometry.", n(outcome.redocked, "sidebar"))?;
    }
    if outcome.daemon_reopened > 0 {
        writeln!(
            out,
            "Reopened the dashboard or daemons tab in {}.",
            n(outcome.daemon_reopened, "session"),
        )?;
    }
    if outcome.daemon_reopen_deferred > 0 {
        writeln!(
            out,
            "Deferred reopening the dashboard or daemons tab in {} (no attached client); attach and re-run `rimz sidebar repair`.",
            n(outcome.daemon_reopen_deferred, "session"),
        )?;
    }
    if outcome.daemon_reopen_failed > 0 {
        writeln!(
            out,
            "Could not reopen the dashboard or daemons tab in {}; re-run `rimz sidebar repair`.",
            n(outcome.daemon_reopen_failed, "session"),
        )?;
    }
    if outcome.reaped > 0 {
        writeln!(
            out,
            "Reaped {}.",
            n(outcome.reaped, "orphaned sidebar process")
        )?;
    }
    if outcome.misdocked > 0 {
        writeln!(
            out,
            "{} still working but not docked.",
            n(outcome.misdocked, "sidebar"),
        )?;
    }
    if outcome.deferred > 0 {
        writeln!(
            out,
            "Deferred {} (no attached client); attach and re-run `rimz sidebar repair`.",
            n(outcome.deferred, "sidebar repair"),
        )?;
    }
    if outcome.failed > 0 {
        writeln!(
            out,
            "{} could not be repaired; attach and re-run `rimz sidebar repair`.",
            n(outcome.failed, "sidebar"),
        )?;
    }
    if outcome.busy > 0 {
        writeln!(
            out,
            "Repair busy in {} (another repair holds the lock); re-run `rimz sidebar repair` when it finishes.",
            n(outcome.busy, "session"),
        )?;
    }
    if outcome.presence_dead
        + outcome.recovered
        + outcome.closed
        + outcome.redocked
        + outcome.reaped
        + outcome.misdocked
        + outcome.deferred
        + outcome.failed
        + outcome.busy
        + outcome.daemon_reopened
        + outcome.daemon_reopen_deferred
        + outcome.daemon_reopen_failed
        == 0
    {
        writeln!(
            out,
            "Sidebar structure is healthy across {}.",
            n(outcome.sessions, "session")
        )?;
    }
    if outcome.failed
        + outcome.deferred
        + outcome.misdocked
        + outcome.busy
        + outcome.daemon_reopen_deferred
        + outcome.daemon_reopen_failed
        > 0
    {
        out.flush()?;
        bail!("Sidebar repair is incomplete; see the report above.");
    }
    Ok(())
}

#[derive(Default)]
struct SnapshotCommand {
    workspace_id: Option<String>,
    mux: Option<MuxName>,
    session_name: Option<String>,
    exclude_pane_id: Option<String>,
    min_pane_cache_ms: Option<u64>,
    json: bool,
    no_produce: bool,
}

struct FrameCommand {
    workspace_id: Option<String>,
    mux: Option<MuxName>,
    session_name: Option<String>,
    width: Option<u16>,
    height: Option<u16>,
    expand: bool,
    section: Option<String>,
}

struct SnapshotContext {
    state: StatePaths,
    runtime: RuntimePaths,
    session_name: Option<String>,
    exclude: Option<PaneId>,
    min_pane_cache_ms: Option<u64>,
}

fn snapshot(globals: &GlobalFlags, command: SnapshotCommand) -> Result<()> {
    if let Some(snapshot) = room_less_snapshot(&command)? {
        return emit_snapshot(&snapshot, command.json);
    }
    let context = resolve_snapshot_context(globals, &command)?;
    if try_emit_consumer_snapshot(&context, !command.no_produce, command.json)? {
        return Ok(());
    }
    let snapshot = producer_snapshot(&context, command.mux, globals)?;
    emit_snapshot(&snapshot, command.json)
}

#[cfg(feature = "testkit")]
fn renderers(globals: &GlobalFlags, json: bool) -> Result<()> {
    #[derive(serde::Serialize)]
    struct Renderer {
        #[serde(skip_serializing_if = "Option::is_none")]
        pane_id: Option<PaneId>,
        instance_id: rimz::ids::SidebarInstanceId,
        session_name: String,
    }

    let context = resolve_snapshot_context(globals, &SnapshotCommand::default())?;
    let renderers: Vec<_> = rimz::sidebar::live_sidebars(&context.runtime)
        .into_iter()
        .map(|sidebar| Renderer {
            pane_id: sidebar.heartbeat.pane_id,
            instance_id: sidebar.heartbeat.instance_id,
            session_name: sidebar.heartbeat.session_name,
        })
        .collect();
    if json {
        return render::json(&renderers);
    }
    let mut out = render::out();
    for renderer in renderers {
        writeln!(
            out,
            "{}  {}",
            renderer.pane_id.as_ref().map_or("-", PaneId::as_str),
            renderer.instance_id,
        )?;
    }
    render::finish(out.flush())
}

#[cfg(feature = "testkit")]
fn click(globals: &GlobalFlags, pane_id: PaneId, column: u16, row: u16) -> Result<()> {
    let context = resolve_snapshot_context(globals, &SnapshotCommand::default())?;
    let sidebars = rimz::sidebar::live_sidebars(&context.runtime);
    let sidebar = sidebars
        .iter()
        .find(|sidebar| sidebar.heartbeat.pane_id.as_ref() == Some(&pane_id))
        .ok_or_else(|| {
            let panes = sidebars
                .iter()
                .filter_map(|sidebar| sidebar.heartbeat.pane_id.as_ref().map(PaneId::as_str))
                .collect::<Vec<_>>()
                .join(", ");
            anyhow!(
                "no live sidebar for {pane_id} in {}; choose a live sidebar pane: {}",
                context.runtime.heartbeat_dir.display(),
                if panes.is_empty() { "(none)" } else { &panes },
            )
        })?;
    rimz::sidebar_pane::app::send_click(
        &sidebar.heartbeat.wakeup_socket,
        &sidebar.heartbeat.instance_id,
        column,
        row,
    )
    .with_context(|| format!("sending click to sidebar {pane_id}"))
}

/// Takes the passive read when the room host has published a pane frame and runs the
/// producer only otherwise, so a value stamped at publication (the stall list) is stamped
/// on both branches.
fn frame(globals: &GlobalFlags, command: FrameCommand) -> Result<()> {
    let snapshot_command = SnapshotCommand {
        workspace_id: command.workspace_id,
        mux: command.mux,
        session_name: command.session_name,
        exclude_pane_id: None,
        min_pane_cache_ms: None,
        json: false,
        no_produce: false,
    };
    if let Some(snapshot) = room_less_snapshot(&snapshot_command)? {
        return render_frame(
            &snapshot,
            None,
            command.width,
            command.height,
            command.expand,
            command.section.as_deref(),
        );
    }
    let context = resolve_snapshot_context(globals, &snapshot_command)?;
    let snapshot = if !pane_fixture_active()
        && let Some(session) = context.session_name.as_deref()
        && published_frame_exists(&context.runtime, session)
    {
        let mut snapshot = PublishedSnapshotReader::new(context.runtime.clone(), session, None)
            .read(&context.state)
            .context("reading the consumer snapshot")?;
        snapshot.stall = rimz::sidebar::stall::read();
        snapshot
    } else {
        producer_snapshot(&context, command.mux, globals)?
    };

    // The live sidebar's own pane size is the frame the user sees; the
    // configured policy over this terminal is only a guess without one.
    let live_size = context
        .session_name
        .as_deref()
        .and_then(|session| rimz::sidebar::live_sidebar_size(&context.runtime, session))
        .map(|size| (size.cols, size.rows));
    render_frame(
        &snapshot,
        live_size,
        command.width,
        command.height,
        command.expand,
        command.section.as_deref(),
    )
}

fn render_frame(
    snapshot: &SidebarSnapshot,
    live_size: Option<(u16, u16)>,
    width: Option<u16>,
    height: Option<u16>,
    expand: bool,
    section: Option<&str>,
) -> Result<()> {
    let sidebar_width = rimz::mux::SidebarWidth::from_config(&snapshot.theme);
    let terminal_size = rimz::mux::detect_terminal_size();
    let width = width
        .or(live_size.map(|(cols, _)| cols))
        .unwrap_or_else(|| {
            terminal_size.map_or_else(
                || sidebar_width.max_cols.get(),
                |(cols, _)| {
                    u16::try_from(sidebar_width.target_cols(u64::from(cols))).unwrap_or(u16::MAX)
                },
            )
        });
    let height = height
        .or(live_size.map(|(_, rows)| rows))
        .unwrap_or_else(|| terminal_size.map_or(24, |(_, rows)| rows));

    let mut out = render::out();
    let write = if let Some(section) = section {
        rimz::sidebar_pane::render::render_section_line_ansi(
            &mut out,
            snapshot,
            width,
            (!expand).then_some(height),
            section,
        )
    } else if expand {
        rimz::sidebar_pane::render::render_expanded_line_ansi(&mut out, snapshot, width)
    } else {
        rimz::sidebar_pane::render::render_fixed_line_ansi(&mut out, snapshot, width, height)
    };
    render::finish(write.and_then(|()| out.flush()))
}

/// A `--workspace-id` with no state root and no `--session-name` names no room
/// on this machine: its snapshot is the empty rollup, read without running the
/// producer, so it neither scaffolds the id's runtime tree nor walks spending.
fn room_less_snapshot(command: &SnapshotCommand) -> Result<Option<SidebarSnapshot>> {
    let (Some(raw), None) = (command.workspace_id.as_deref(), &command.session_name) else {
        return Ok(None);
    };
    let state =
        StatePaths::for_workspace(raw.parse::<WorkspaceId>()?).context("preparing state paths")?;
    if state.root.is_dir() {
        return Ok(None);
    }
    let mut snapshot = rimz::sidebar::consumer::rollup_snapshot(&state, &mut RollupCursor::new())
        .context("reading the empty rollup")?;
    snapshot.apply_machine_config(&rimz::config::MachineConfig::load_lenient());
    Ok(Some(snapshot))
}

fn resolve_snapshot_context(
    globals: &GlobalFlags,
    command: &SnapshotCommand,
) -> Result<SnapshotContext> {
    let mut resolved_session = None;
    let workspace_id = match command.workspace_id.as_deref() {
        Some(raw) => raw.parse::<WorkspaceId>()?,
        None => {
            let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())?;
            resolved_session = Some(workspace.session_name.clone());
            workspace.workspace_id
        }
    };
    let state = StatePaths::for_workspace(workspace_id.clone()).context("preparing state paths")?;
    let runtime = super::runtime_paths_for(workspace_id)?;
    let session_name = command
        .session_name
        .clone()
        .or(resolved_session)
        .or_else(|| {
            record::read(&state.workspace_record)
                .ok()
                .map(|record| record.session_name)
        });
    let exclude = command
        .exclude_pane_id
        .as_deref()
        .map(PaneId::parse)
        .transpose()?;
    Ok(SnapshotContext {
        state,
        runtime,
        session_name,
        exclude,
        min_pane_cache_ms: command.min_pane_cache_ms,
    })
}

fn try_emit_consumer_snapshot(
    context: &SnapshotContext,
    produce: bool,
    json: bool,
) -> Result<bool> {
    if produce || pane_fixture_active() {
        return Ok(false);
    }
    let Some(session) = context.session_name.as_deref() else {
        return Ok(false);
    };
    let snapshot =
        PublishedSnapshotReader::new(context.runtime.clone(), session, context.exclude.clone())
            .read(&context.state)
            .context("reading the consumer snapshot")?;
    emit_snapshot(&snapshot, json)?;
    Ok(true)
}

fn producer_snapshot(
    context: &SnapshotContext,
    mux: Option<MuxName>,
    globals: &GlobalFlags,
) -> Result<SidebarSnapshot> {
    let mux = mux
        .or(globals.mux)
        .or_else(|| rimz::mux::auto_detect_backend(None).ok());
    let opts = InspectOptions {
        target: mux.zip(context.session_name.clone()),
        exclude: context.exclude.clone(),
        min_pane_cache_ms: context.min_pane_cache_ms,
    };
    let mut snapshot = produce_snapshot_with_refresh(
        &mut RollupCursor::new(),
        &context.state,
        &context.runtime,
        &opts,
    )?;
    snapshot.stall = rimz::sidebar::stall::read();
    Ok(snapshot)
}

fn emit_snapshot(snapshot: &SidebarSnapshot, json: bool) -> Result<()> {
    if json {
        render::json_pretty(snapshot)
    } else {
        let waiting = status_tally(snapshot, rimz::agents::AgentStatus::Waiting);
        let failed = status_tally(snapshot, rimz::agents::AgentStatus::Failed);
        let waiting_style = if waiting > 0 {
            render::palette::warn()
        } else {
            render::palette::muted()
        };
        let failed_style = if failed > 0 {
            render::palette::alarm()
        } else {
            render::palette::muted()
        };
        let mut kv = render::KeyVals::new();
        kv.push(
            "Workspace",
            render::cell(snapshot.display_name.to_string()).fg(render::palette::accent()),
        );
        kv.push(
            "Worktree groups",
            render::cell(snapshot.worktree_groups.len().to_string()),
        );
        kv.push(
            "Waiting",
            render::cell(waiting.to_string()).fg(waiting_style),
        );
        kv.push("Failed", render::cell(failed.to_string()).fg(failed_style));
        render::finish(kv.render(&mut render::out()))
    }
}

fn status_tally(snapshot: &SidebarSnapshot, status: rimz::agents::AgentStatus) -> usize {
    snapshot
        .worktree_groups
        .iter()
        .flat_map(|group| &group.status_counts)
        .filter(|count| count.status == status)
        .map(|count| count.count)
        .sum()
}

fn serve(
    globals: &GlobalFlags,
    workspace_id: Option<String>,
    mux: Option<MuxName>,
    session_name: Option<String>,
    tick_seconds: u64,
    refresh_ms: Option<u16>,
) -> Result<()> {
    let mux = match mux {
        Some(mux) => mux,
        None => rimz::mux::auto_detect_backend(globals.mux)?,
    };
    let Some(own_pane) = rimz::mux::own_pane_id(mux) else {
        bail!(
            "rimz sidebar serve: not inside a {mux} pane; rimz sidebar serve runs only in the sidebar pane the room spawns"
        );
    };
    let (workspace_id, session_name) = resolve_serve_identity(globals, workspace_id, session_name)?;
    let config = rimz::sidebar_pane::supervise::SupervisorConfig {
        workspace_id,
        mux,
        session_name,
        instance_id: rimz::sidebar_pane::supervise::instance_id(),
        tick_seconds,
        refresh_ms_override: refresh_ms,
        own_pane,
    };
    rimz::sidebar_pane::supervise::run(config)?;
    Ok(())
}

fn host(workspace_id: WorkspaceId, mux: MuxName, session_name: String) -> Result<()> {
    let machine_config = rimz::config::MachineConfig::load_lenient();
    let room = rimz::sidebar_pane::app::RoomConfig {
        workspace_id,
        mux,
        session_name,
        tick_seconds: 1,
        timezone: machine_config.time_zone(),
        notification_prefs: machine_config.notifications.clone(),
    };
    rimz::sidebar_pane::host::run(room).context("hosting sidebar panes")
}

fn resolve_serve_identity(
    globals: &GlobalFlags,
    workspace_id: Option<String>,
    session_name: Option<String>,
) -> Result<(WorkspaceId, String)> {
    let needs_workspace_resolve = workspace_id.is_none() || session_name.is_none();
    let resolved = if needs_workspace_resolve {
        Some(WorkspaceResolver::resolve_participant(
            ".",
            globals.root.clone(),
        )?)
    } else {
        None
    };
    let workspace_id = match workspace_id {
        Some(raw) => raw.parse::<WorkspaceId>()?,
        None => resolved
            .as_ref()
            .ok_or_else(|| anyhow!("workspace_id missing but workspace was not resolved"))?
            .workspace_id
            .clone(),
    };
    let session_name = match session_name {
        Some(name) => name,
        None => resolved
            .as_ref()
            .ok_or_else(|| anyhow!("session_name missing but workspace was not resolved"))?
            .session_name
            .clone(),
    };
    Ok((workspace_id, session_name))
}

fn wake(globals: &GlobalFlags, workspace_id: Option<String>, wake: ZellijWake) -> Result<()> {
    let workspace_id = match workspace_id.as_deref() {
        Some(raw) => raw.parse::<WorkspaceId>()?,
        None => WorkspaceResolver::resolve_participant(".", globals.root.clone())?.workspace_id,
    };
    let runtime =
        RuntimePaths::for_workspace(workspace_id.clone()).context("preparing runtime paths")?;
    let state = StatePaths::for_workspace(workspace_id.clone()).context("preparing state paths")?;
    match ingest_zellij_wake(&state, &runtime, &wake).context("ingesting Zellij presence wake")? {
        ZellijWakeOutcome::RejectedStaleWriter => {
            std::process::exit(rimz::sidebar::presence::STALE_WRITER_EXIT_CODE)
        }
        ZellijWakeOutcome::Accepted {
            events,
            panes_observed_at_ms,
        } => {
            for event in events {
                broadcast_wake_event(
                    &runtime,
                    wake.session_name.as_deref(),
                    event,
                    panes_observed_at_ms,
                );
            }
        }
    }
    Ok(())
}

fn broadcast_wake_event(
    runtime: &RuntimePaths,
    session_name: Option<&str>,
    event: SidebarEvent,
    panes_observed_at_ms: Option<u64>,
) {
    if let Err(err) =
        rimz::wakeup::broadcast_with_observation(runtime, session_name, event, panes_observed_at_ms)
    {
        tracing::debug!(error = %err, "presence poke: event datagram failed");
    }
}

/// Focus the session's sidebar pane, the global focus-key target. `--toggle`
/// returns to the work pane behind the sidebar when already on it (the one the
/// room last saw focused in that tab, else the first), so one key reaches the
/// sidebar and goes back. The session is the keypress's `--session-name` (the
/// tmux binding resolves it per room); a bare invocation resolves the room from
/// the cwd. Focus takes only the session; the Zellij roster resolves the
/// workspace from RimZ's known-session registry when the off-server
/// `run-shell` child has no room cwd.
fn focus(globals: &GlobalFlags, session_name: Option<String>, toggle: bool) -> Result<()> {
    let session_name = match session_name {
        Some(name) => name,
        None => WorkspaceResolver::resolve_participant(".", globals.root.clone())?.session_name,
    };
    let mux = rimz::mux::auto_detect_backend(globals.mux)?;
    let backend = rimz::mux::backend_for(mux);
    let listing = backend
        .list_panes(rimz::mux::PaneListOptions {
            session_name: Some(session_name.clone()),
            ..Default::default()
        })
        .context("listing panes")?;
    let focused_pane = backend
        .client_view(rimz::mux::ClientFocusOptions {
            session_name: Some(session_name.clone()),
            ..Default::default()
        })
        .map(|view| {
            let mut viewed = view.viewed_panes;
            viewed.sort_by_key(ToString::to_string);
            viewed.dedup();
            viewed
        });
    let focused_pane = match focused_pane {
        Ok(viewed) => match viewed.as_slice() {
            [pane] => Some(pane.clone()),
            _ if toggle => bail!(
                "sidebar toggle requires one attached client view; found {} distinct views",
                viewed.len()
            ),
            _ => None,
        },
        Err(err) if toggle => {
            return Err(err).context("sampling attached client focus for sidebar toggle");
        }
        Err(_) => None,
    };
    let focused_tab = focused_pane.as_ref().and_then(|pane| {
        listing
            .panes
            .iter()
            .find(|candidate| &candidate.pane_id == pane)
            .and_then(|candidate| candidate.view_id.clone())
    });
    let Some(sidebar) = rimz::pane::select_sidebar_pane(&listing.panes, &[focused_tab])
        .map(|pane| pane.pane_id.clone())
    else {
        bail!("session {session_name} has no sidebar pane to focus");
    };
    let on_sidebar = focused_pane.as_ref() == Some(&sidebar);
    let workspace = rimz::room::session::workspace_record_for_session(&session_name)?
        .ok_or_else(|| anyhow::anyhow!("session {session_name} is not a managed RimZ room"))?;
    let runtime = RuntimePaths::for_project_root(&workspace.project_root)?;
    let target = if toggle && on_sidebar {
        super::sidebar_work_pane(&listing.panes, &sidebar, &runtime, &session_name)
            .map(|pane| pane.pane_id.clone())
    } else {
        Some(sidebar)
    };
    if let Some(target) = target {
        rimz::mux::focus_anchor::execute_action(backend.as_ref(), &runtime, &session_name, target)
            .context("focusing pane")?;
    }
    Ok(())
}

/// Focus the work pane behind `from_pane` and split it as a split key pressed
/// there would, except on a tmux stack member with other members, where the
/// backend opens the pane beside the whole stack. Focus moves first: a
/// focus-taking directional split on Zellij lands on the client's focused pane
/// whatever pane it names.
fn split(
    globals: &GlobalFlags,
    direction: SplitSide,
    from_pane: &PaneId,
    session_name: &str,
) -> Result<()> {
    let backend = rimz::mux::backend_for(rimz::mux::auto_detect_backend(globals.mux)?);
    let listing = backend
        .list_panes(rimz::mux::PaneListOptions {
            session_name: Some(session_name.to_owned()),
            ..Default::default()
        })
        .context("listing panes")?;
    if !listing
        .panes
        .iter()
        .any(|pane| &pane.pane_id == from_pane && pane.is_rimz_sidebar())
    {
        bail!("pane {from_pane} is not a RimZ sidebar in session {session_name}");
    }
    let workspace = rimz::room::session::workspace_record_for_session(session_name)?
        .ok_or_else(|| anyhow!("session {session_name} is not a managed RimZ room"))?;
    let runtime = RuntimePaths::for_project_root(&workspace.project_root)?;
    let Some(work_pane) =
        super::sidebar_work_pane(&listing.panes, from_pane, &runtime, session_name)
    else {
        writeln!(
            render::err(),
            "rimz: sidebar is the only pane in its view; nothing to split"
        )?;
        return Ok(());
    };
    rimz::mux::focus_anchor::execute_action(
        backend.as_ref(),
        &runtime,
        session_name,
        work_pane.pane_id.clone(),
    )
    .context("focusing the work pane before the split")?;
    backend
        .split_pane(rimz::mux::SplitPaneOptions {
            target: rimz::mux::SplitTarget::SessionPane {
                session_name: session_name.to_owned(),
                pane_id: work_pane.pane_id.clone(),
            },
            cwd: work_pane.cwd.clone(),
            placement: rimz::mux::SplitPlacement::Directional(match direction {
                SplitSide::Right => rimz::mux::SplitDirection::Right,
                SplitSide::Down => rimz::mux::SplitDirection::Down,
            }),
            focus: true,
            ..Default::default()
        })
        .context("splitting the work pane")?;
    Ok(())
}

struct NotifyTestCommand {
    target: String,
    worktree: Option<String>,
    title: Option<String>,
    body: Option<String>,
    kind: String,
    force_bell: bool,
    no_command: bool,
}

fn notify_test(globals: &GlobalFlags, command: NotifyTestCommand) -> Result<()> {
    let prefs = &rimz::config::MachineConfig::load_lenient().notifications;
    if !prefs.enabled {
        anyhow::bail!(
            "Notifications are disabled: set `[notifications] enabled = true` in the RimZ config on this machine (`rimz config path`) to deliver this test."
        );
    }
    let resolved = resolve_sidebar_targets(globals, &command.target, command.worktree.as_deref())?;
    let notification_kind = notification_kind_from_cli(&command.kind)?;
    let labels = resolved
        .rows
        .iter()
        .map(rimz::sidebar::unread::row_label)
        .collect::<Vec<_>>();
    let title = command
        .title
        .unwrap_or_else(|| "RimZ: notification test".to_owned());
    let body = command
        .body
        .unwrap_or_else(|| format!("Testing notification delivery for {}.", labels.join(", ")));
    let agents = resolved
        .rows
        .iter()
        .map(|row| NotificationAgent {
            kind: AgentKind::new_unchecked(row.name.clone()),
            agent_id: AgentSessionId::from(row.id.clone()),
            label: rimz::sidebar::unread::row_label(row),
            handle: row.display_name().to_owned(),
            worktree: row
                .worktree_branch
                .clone()
                .or_else(|| row.lane_path().map(ToOwned::to_owned)),
            task: row.task().map(str::to_owned),
            pane_id: row.pane.as_ref().map(|pane| pane.pane_id.clone()),
            root: row.lane_path().map(ToOwned::to_owned),
            ask_id: None,
            new_status: row.status(),
        })
        .collect::<Vec<_>>();
    let notification = Notification {
        agents,
        notification_kind,
        title,
        body,
        unread_count: None,
    };
    if !command.no_command {
        rimz::sidebar::notify::spawn_notify_handlers(prefs, &notification);
    }
    let panes = resolved
        .rows
        .iter()
        .filter_map(|row| row.pane.as_ref().map(|pane| pane.pane_id.clone()))
        .collect::<Vec<_>>();
    rimz::wakeup::broadcast(
        &resolved.runtime,
        Some(&resolved.workspace.session_name),
        SidebarEvent::Notify {
            title: notification.title.clone(),
            body: notification.body.clone(),
            panes,
            recheck_unread: !command.force_bell,
            notification_kind: Some(notification.kind_env().to_owned()),
        },
    )
    .context("broadcasting notify-test event")?;
    emit_hidden_count("Notification test sent", resolved.rows.len())
}

struct ResolvedSidebarTargets {
    workspace: rimz::ResolvedWorkspace,
    runtime: RuntimePaths,
    rows: Vec<SidebarRow>,
}

fn resolve_sidebar_targets(
    globals: &GlobalFlags,
    target: &str,
    worktree: Option<&str>,
) -> Result<ResolvedSidebarTargets> {
    rimz::address::require_mention(target)?;
    let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())?;
    let store = super::require_existing_store(&workspace)?;
    let runtime = store.runtime_paths().clone();
    runtime.ensure_dirs().context("preparing runtime paths")?;
    let channel = current_channel(&workspace, Some(&store)).address_context();
    let rows = super::resolve_hint(
        target,
        rimz::sidebar::marks::resolve(&workspace, &store, target, worktree, &channel, globals.mux)
            .map_err(|error| match error {
                rimz::sidebar::marks::MarkErr::Target(error) => anyhow::Error::from(error),
                error => error.into(),
            }),
    )?;
    Ok(ResolvedSidebarTargets {
        workspace,
        runtime,
        rows,
    })
}

fn notification_kind_from_cli(value: &str) -> Result<NotificationKind> {
    match value {
        "waiting" => Ok(NotificationKind::Waiting),
        "failed" => Ok(NotificationKind::Failed),
        "paused" => Ok(NotificationKind::Paused),
        "loop_disabled" => Ok(NotificationKind::LoopDisabled),
        "success" => Ok(NotificationKind::Success),
        "coalesced" => Ok(NotificationKind::Coalesced),
        "reminder" => Ok(NotificationKind::Reminder),
        other => bail!("unknown notification kind `{other}`"),
    }
}

fn emit_hidden_count(label: &str, count: usize) -> Result<()> {
    let mut kv = render::KeyVals::new();
    kv.push(
        label,
        render::cell(count.to_string()).fg(render::palette::accent()),
    );
    kv.render(&mut render::out())?;
    Ok(())
}

#[cfg(test)]
mod tests;
