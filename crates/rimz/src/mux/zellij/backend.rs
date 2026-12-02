//! Zellij [`MuxBackend`](crate::mux::MuxBackend) trait implementation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::super::mount_proof::{MountProof, prove_sidebar_mount, sidebar_build_identity};
use super::layout::{TempLayoutFile, render_background_view_layout, render_tab_layout};
use super::pane_topology::{
    PaneTopologyCache, PaneTopologyPane, ZellijPaneId, read_pane_topology_cache,
};
use super::parse::{
    classify_session_not_found, is_session_not_found, is_transient_list_reply,
    live_session_name_from_line, parse_client_view, terminal_client_ids,
};
use super::raw_pane::{
    first_proven_view_cols, floating_panes_in_anchor_view, is_daemon_host_pane, is_sidebar_pane,
    sidebar_geometry_off_spec, tab_fullscreen_active,
};
use super::sidebar::DockOutcome;
use super::tab_owner;
use super::{
    HEALTH_PROBE_RETRY_DELAY, RECONCILE_LIST_TIMEOUT, ZellijBackend, env_prefixed, output_error,
};
use crate::disk::paths::RuntimePaths;
use crate::ids::{MuxName, PaneId, WorkspaceId};
use crate::mux::popup::{PopupArea, PopupSize};
use crate::mux::tab_name::{TabNameIntent, TabOwnerRecord};
use crate::mux::{
    BackgroundViewLaunch, BackgroundViewOptions, CachedPaneRoster, ClientFocusOptions, ClientView,
    CommandSpec, CompanionAppendErr, CompanionPaneAppend, DaemonView, MuxBackend, MuxErr,
    PaneCapture, PaneListOptions, PaneListing, ReconcileAddErr, ReconcileAddOutcome, ReconcilePane,
    ReconcilePaneRole, ReconcileScope, Result, ResumeTab, ResumeTabShape, ResumeTabUnconfirmed,
    SessionHealth, SessionLiveness, SessionOptions, SidebarLiveness, SidebarLivenessSource,
    SidebarPaneOptions, SidebarRecovery, SplitDirection, SplitPaneOptions, SplitPlacement,
    SplitTarget, TabOptions, ViewSidebars, confirm_resume_tab_shapes, ensure_pane_backend,
    execute_close_plan, execute_reconcile_plan, group_reconcile_panes, memoized_version,
};
use crate::mux::{PaneRect, ViewGeometry};
use crate::pane::keys::{BRACKET_PASTE_CLOSE, BRACKET_PASTE_OPEN, NamedKey, paste_payload};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub(super) struct RawTab {
    pub(super) name: String,
    pub(super) tab_id: u64,
    /// The tab's current index, from 0; `go-to-tab` counts from 1.
    #[serde(default)]
    pub(super) position: Option<u64>,
    #[serde(default)]
    selectable_tiled_panes_count: u64,
    /// Some client is viewing this tab.
    #[serde(default)]
    active: bool,
    #[serde(default)]
    viewport_columns: u16,
    #[serde(default)]
    viewport_rows: u16,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawListedPane {
    pub(super) id: u64,
    #[serde(default)]
    pub(super) is_plugin: bool,
    #[serde(default)]
    is_fullscreen: bool,
    #[serde(default)]
    is_held: bool,
    #[serde(default)]
    exited: bool,
    #[serde(default)]
    is_suppressed: bool,
    #[serde(default)]
    is_floating: bool,
    /// Stable Zellij tab id accepted by `new-pane --tab-id`.
    #[serde(default)]
    tab_id: Option<u64>,
    /// Current on-screen tab position. Every supported Zellij emits it; a
    /// listing without it falls back to `tab_id`.
    #[serde(default)]
    tab_position: Option<u64>,
    #[serde(default)]
    tab_name: Option<String>,
    #[serde(default)]
    pane_columns: Option<u64>,
    #[serde(default)]
    pane_rows: Option<u64>,
    #[serde(default)]
    pane_content_rows: Option<u16>,
    #[serde(default)]
    pane_content_columns: Option<u16>,
    #[serde(default)]
    pane_x: Option<u64>,
    #[serde(default)]
    pane_y: Option<u64>,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    terminal_command: Option<String>,
    /// Live foreground command, falling back to the pane shell, that Zellij
    /// reads from the pane's pty for every listing.
    #[serde(default)]
    pane_command: Option<String>,
    #[serde(default)]
    pane_cwd: Option<String>,
}

impl From<RawListedPane> for PaneTopologyPane {
    fn from(pane: RawListedPane) -> Self {
        Self {
            id: pane.id,
            is_plugin: pane.is_plugin,
            is_fullscreen: pane.is_fullscreen,
            is_held: pane.is_held,
            exited: pane.exited,
            is_suppressed: pane.is_suppressed,
            is_floating: pane.is_floating,
            tab_position: pane.tab_position.or(pane.tab_id).unwrap_or_default(),
            tab_viewed: false,
            stable_tab_id: pane.tab_id,
            tab_name: pane.tab_name,
            pane_columns: pane.pane_columns,
            pane_x: pane.pane_x,
            title: pane.title,
            pane_command: pane.pane_command.filter(|command| !command.is_empty()),
            pane_cwd: pane.pane_cwd.filter(|cwd| !cwd.is_empty()),
            pane_pid: None,
            terminal_command: pane.terminal_command,
        }
    }
}

fn record_tab_birth(
    tabs: &mut BTreeMap<u64, TabOwnerRecord>,
    tab_id: u64,
    base: &str,
    panes: &[RawListedPane],
) {
    let founders = panes
        .iter()
        .filter(|pane| {
            pane.tab_id == Some(tab_id)
                && !pane.is_plugin
                && pane.title.as_deref() != Some(crate::pane::SIDEBAR_CHROME_TITLE)
        })
        .map(|pane| PaneId::from(ZellijPaneId::Terminal(pane.id)))
        .collect();
    let live_tab_ids = panes
        .iter()
        .filter_map(|pane| pane.tab_id)
        .collect::<BTreeSet<_>>();
    tabs.retain(|id, _| live_tab_ids.contains(id));
    tabs.insert(
        tab_id,
        TabOwnerRecord {
            base: base.to_owned(),
            founders,
        },
    );
}

fn merge_topology_enrichment(cache: &mut PaneTopologyCache, prior: PaneTopologyCache) {
    let enrichment = prior
        .panes
        .into_iter()
        .map(|pane| {
            (
                pane.native_id(),
                (
                    pane.pane_command,
                    pane.pane_cwd,
                    pane.pane_pid,
                    pane.pane_columns,
                    pane.pane_x,
                    pane.tab_viewed,
                ),
            )
        })
        .collect::<HashMap<_, _>>();
    for pane in &mut cache.panes {
        let Some((command, cwd, pid, columns, x, tab_viewed)) = enrichment.get(&pane.native_id())
        else {
            continue;
        };
        pane.tab_viewed |= *tab_viewed;
        if pane.pane_command.is_none() {
            pane.pane_command.clone_from(command);
        }
        if pane.pane_cwd.is_none() {
            pane.pane_cwd.clone_from(cwd);
        }
        if pane.pane_pid.is_none() {
            pane.pane_pid = *pid;
        }
        if pane.pane_columns.is_none() {
            pane.pane_columns = *columns;
        }
        if pane.pane_x.is_none() {
            pane.pane_x = *x;
        }
    }
}

fn deadline_remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
}

fn split_direction(direction: SplitDirection) -> &'static str {
    match direction {
        SplitDirection::Right => "right",
        SplitDirection::Down => "down",
    }
}

pub(super) fn confirm_tab_action(mut probe: impl FnMut() -> Result<bool>) -> Result<bool> {
    for attempt in 0..super::FOCUS_RESTORE_ATTEMPTS {
        if probe()? {
            return Ok(true);
        }
        if attempt + 1 < super::FOCUS_RESTORE_ATTEMPTS {
            std::thread::sleep(super::FOCUS_RESTORE_RETRY_DELAY);
        }
    }
    Ok(false)
}

impl ZellijBackend {
    pub(super) fn existing_attach_with_style(
        &self,
        name: &str,
        style: crate::config::RoomStyle,
    ) -> CommandSpec {
        let command = self.cmd().args(["attach", name]);
        if style == crate::config::RoomStyle::Rimz {
            return command.args(["options", "--default-mode", "locked"]);
        }
        command
    }

    pub(super) fn supports_no_focus(&self) -> bool {
        self.version()
            .ok()
            .as_deref()
            .and_then(super::parse_version)
            .is_some_and(|version| version >= super::MIN_NO_FOCUS_ZELLIJ_VERSION)
    }

    pub(super) fn supports_session_ids(&self) -> bool {
        self.version()
            .ok()
            .as_deref()
            .and_then(super::parse_version)
            .is_some_and(|version| version >= super::MIN_SESSION_ID_ZELLIJ_VERSION)
    }

    pub(super) fn uses_bars_link_plugin(&self) -> bool {
        self.version()
            .ok()
            .as_deref()
            .and_then(super::parse_version)
            .is_some_and(|version| version >= super::MIN_BARS_LINK_PLUGIN_ZELLIJ_VERSION)
    }

    pub(super) fn default_background_plugins(
        &self,
    ) -> super::background_plugins::DefaultBackgroundPlugins {
        if self.uses_bars_link_plugin() {
            super::background_plugins::DefaultBackgroundPlugins::BarsLink
        } else {
            super::background_plugins::DefaultBackgroundPlugins::Link
        }
    }

    pub(super) fn births_focused_tab_first(&self) -> bool {
        self.version()
            .ok()
            .as_deref()
            .and_then(super::parse_version)
            .is_some_and(|version| version >= super::MIN_DETACHED_TAB_ZERO_FOCUS_ZELLIJ_VERSION)
    }

    pub(super) fn unloads_plugins_without_clients(&self) -> bool {
        self.version()
            .ok()
            .as_deref()
            .and_then(super::parse_version)
            .is_some_and(|version| version >= super::MIN_CLIENT_SCOPED_PLUGINS_ZELLIJ_VERSION)
    }

    pub(super) fn session_has_no_attached_clients(&self, session: &str, timeout: Duration) -> bool {
        self.client_view(ClientFocusOptions {
            session_name: Some(session.to_owned()),
            command_timeout: Some(timeout),
        })
        .is_ok_and(|view| view.presence.human_clients == 0)
    }

    fn listed_view_panes(
        &self,
        session: &str,
        anchor: &PaneId,
        timeout: Duration,
    ) -> Result<Option<Vec<RawListedPane>>> {
        ensure_pane_backend(anchor, MuxName::Zellij)?;
        let listed = self.raw_listed_panes(session, timeout)?;
        let native = ZellijPaneId::try_from(anchor).ok();
        let Some(tab) = listed
            .iter()
            .find(|pane| {
                Some(if pane.is_plugin {
                    ZellijPaneId::Plugin(pane.id)
                } else {
                    ZellijPaneId::Terminal(pane.id)
                }) == native
            })
            .and_then(|pane| pane.tab_id)
        else {
            return Ok(None);
        };
        Ok(Some(
            listed
                .into_iter()
                .filter(|pane| pane.tab_id == Some(tab))
                .collect(),
        ))
    }

    fn pane_rectangle(pane: &RawListedPane) -> Option<PaneRect> {
        let (Some(x), Some(y), Some(cols), Some(rows)) =
            (pane.pane_x, pane.pane_y, pane.pane_columns, pane.pane_rows)
        else {
            return None;
        };
        if cols == 0 || rows == 0 {
            return None;
        }
        x.checked_add(cols)?;
        y.checked_add(rows)?;
        Some(PaneRect {
            pane_id: PaneId::from_parts(
                MuxName::Zellij,
                format!(
                    "{}_{id}",
                    if pane.is_plugin { "plugin" } else { "terminal" },
                    id = pane.id,
                ),
            ),
            x,
            y,
            cols,
            rows,
        })
    }

    fn companion_append_target(
        &self,
        session: &str,
        anchor: &PaneId,
        timeout: Duration,
    ) -> Result<Option<PaneId>> {
        let Some(listed) = self.listed_view_panes(session, anchor, timeout)? else {
            return Ok(None);
        };
        let mut work = Vec::new();
        for pane in listed {
            if pane.is_fullscreen || pane.is_suppressed {
                return Ok(None);
            }
            if pane.is_plugin
                || pane.is_floating
                || pane.title.as_deref() == Some(crate::pane::SIDEBAR_CHROME_TITLE)
            {
                continue;
            }
            let Some(rect) = Self::pane_rectangle(&pane) else {
                return Ok(None);
            };
            let content_rows = pane
                .pane_content_rows
                .map(u64::from)
                .unwrap_or_else(|| rect.rows.saturating_sub(2));
            work.push((rect, content_rows));
        }
        let Some((tallest, content_rows)) = work.iter().max_by_key(|(rect, _)| rect.rows) else {
            return Ok(None);
        };
        if work
            .iter()
            .any(|(rect, _)| rect.x != tallest.x || rect.cols != tallest.cols)
            || work.iter().filter(|(rect, _)| rect.rows > 1).count() > 1
            || content_rows.saturating_sub(1) < crate::mux::COMPANION_STACK_MIN_CONTENT_ROWS
        {
            return Ok(None);
        }
        Ok(work
            .into_iter()
            .max_by_key(|(rect, _)| rect.y)
            .map(|(rect, _)| rect.pane_id))
    }

    fn restore_background_split_focus(
        &self,
        placement: SplitPlacement,
        focus: bool,
        session_name: &str,
        workspace_id: Option<WorkspaceId>,
        target_pane: Option<&PaneId>,
        restore: Option<&PaneId>,
    ) {
        if let Some(restore) = restore {
            if let Some(workspace_id) = workspace_id.as_ref() {
                let _ = self.restore_attached_client_focus(session_name, workspace_id, restore);
            } else {
                let _ = self.focus_pane(restore, Some(session_name));
            }
            return;
        }
        if placement == SplitPlacement::Stacked || focus {
            return;
        }
        let Some(target_pane) = target_pane else {
            return;
        };
        if let Some(workspace_id) = workspace_id
            && let Ok(runtime) = self.runtime_paths_for_workspace(workspace_id)
        {
            let _ = execute_focus_restoration(
                self,
                &runtime,
                session_name,
                target_pane,
                None,
                crate::mux::focus_anchor::FocusDispatchRetries::default(),
            );
        } else {
            let _ = self.focus_pane(target_pane, Some(session_name));
        }
    }

    pub(super) fn tab_id_for_pane(&self, session_name: &str, pane: &PaneId) -> Result<u64> {
        self.tab_id_for_pane_within(session_name, pane, super::super::COMMAND_TIMEOUT)
    }

    fn tab_id_for_pane_within(
        &self,
        session_name: &str,
        pane: &PaneId,
        timeout: Duration,
    ) -> Result<u64> {
        self.tab_for_pane_within(session_name, pane, timeout)
            .map(|(tab_id, _, _)| tab_id)
    }

    /// The stable id and current name of the tab holding `pane`, from one
    /// listing.
    fn tab_for_pane_within(
        &self,
        session_name: &str,
        pane: &PaneId,
        timeout: Duration,
    ) -> Result<(u64, Option<String>, Vec<RawListedPane>)> {
        let pane_id = ZellijPaneId::try_from(pane)
            .ok()
            .and_then(ZellijPaneId::terminal_id)
            .ok_or_else(|| {
                output_error(format!("target pane `{pane}` has no numeric Zellij id"))
            })?;
        let listed = self.raw_listed_panes(session_name, timeout)?;
        listed
            .iter()
            .find(|candidate| !candidate.is_plugin && candidate.id == pane_id)
            .and_then(|candidate| {
                let tab_id = candidate.tab_id?;
                Some((tab_id, candidate.tab_name.clone()))
            })
            .map(|(tab_id, name)| (tab_id, name, listed))
            .ok_or_else(|| {
                output_error(format!(
                    "target pane `{pane}` is absent from session `{session_name}`"
                ))
            })
    }

    pub(super) fn raw_listed_panes(
        &self,
        session_name: &str,
        timeout: Duration,
    ) -> Result<Vec<RawListedPane>> {
        let spec = self
            .zellij_action(session_name)
            .args(["list-panes", "--all", "--json"]);
        self.retry_action_reply(
            session_name,
            spec,
            timeout,
            false,
            "`list-panes --all --json` returned no array on every attempt",
            |stdout| {
                if is_transient_list_reply(stdout) {
                    return None;
                }
                Some(serde_json::from_slice(stdout).map_err(|err| {
                    output_error(format!("parsing `list-panes --all --json`: {err}"))
                }))
            },
        )
    }

    fn retry_action_reply<T>(
        &self,
        session_name: &str,
        spec: CommandSpec,
        timeout: Duration,
        stdout_is_content: bool,
        unanswered_error: &str,
        read: impl Fn(&[u8]) -> Option<Result<T>>,
    ) -> Result<T> {
        let deadline = Instant::now() + timeout;
        let timeout_error = || MuxErr::Timeout {
            program: spec.program.clone(),
            args: spec.args.join(" "),
            timeout,
        };
        let mut remaining = timeout;
        for attempt in 0..super::TRANSIENT_EMPTY_ATTEMPTS {
            if attempt > 0 {
                remaining = deadline_remaining(deadline).ok_or_else(timeout_error)?;
                std::thread::sleep(super::TRANSIENT_EMPTY_RETRY_DELAY.min(remaining));
                remaining = deadline_remaining(deadline).ok_or_else(timeout_error)?;
            }
            let output = spec.run_with_timeout(remaining).map_err(|err| match err {
                // A rerun runs on what is left of the budget; the caller reads its own bound.
                MuxErr::Timeout { program, args, .. } => MuxErr::Timeout {
                    program,
                    args,
                    timeout,
                },
                err => classify_session_not_found(err, session_name),
            })?;
            if is_session_not_found(&output.stderr)
                || (!stdout_is_content && is_session_not_found(&output.stdout))
            {
                return Err(MuxErr::SessionNotFound {
                    session: session_name.to_owned(),
                });
            }
            if let Some(answer) = read(&output.stdout) {
                return answer;
            }
        }
        Err(output_error(unanswered_error))
    }

    fn live_session_health(&self, name: &str) -> SessionHealth {
        self.live_session_health_within(name, self.health_probe_timeout())
    }

    fn live_session_health_within(&self, name: &str, budget: Duration) -> SessionHealth {
        let deadline = Instant::now() + budget;
        let mut remaining = budget;
        let last_error = loop {
            match self.raw_listed_panes(name, remaining) {
                Ok(_) => return SessionHealth::Healthy,
                Err(err) => {
                    let Some(wait_budget) = deadline_remaining(deadline) else {
                        break err;
                    };
                    std::thread::sleep(HEALTH_PROBE_RETRY_DELAY.min(wait_budget));
                    let Some(next_budget) = deadline_remaining(deadline) else {
                        break err;
                    };
                    remaining = next_budget;
                }
            }
        };
        tracing::warn!(
            session = %name,
            tags.operation = "zellij.session_health",
            error = &last_error as &dyn std::error::Error,
            "live zellij room did not answer the native health probe",
        );
        SessionHealth::Unresponsive
    }

    pub(super) fn authoritative_pane_listing(
        &self,
        session_name: &str,
        runtime_paths: Option<&RuntimePaths>,
        workspace_id: Option<&WorkspaceId>,
        timeout: Duration,
    ) -> Result<PaneTopologyCache> {
        let observed_at_ms = crate::utils::time::unix_now_ms();
        let listed = self.raw_listed_panes(session_name, timeout)?;
        let mut cache = PaneTopologyCache {
            session_name: session_name.to_owned(),
            produced_at_ms: observed_at_ms,
            writer: None,
            focused_pane: None,
            clients_withheld: false,
            clients: None,
            panes: listed.into_iter().map(Into::into).collect(),
        };
        let runtime = runtime_paths
            .cloned()
            .or_else(|| workspace_id.and_then(|id| self.runtime_paths_for_authoritative(id)));
        if let Some(runtime) = runtime
            && let Some(prior) = read_pane_topology_cache(&runtime, session_name)
        {
            merge_topology_enrichment(&mut cache, prior);
        }
        for pane in &mut cache.panes {
            if pane
                .pane_command
                .as_deref()
                .is_some_and(crate::pane::command_is_launch_chrome)
            {
                pane.pane_command = None;
            }
        }
        Ok(cache)
    }

    fn runtime_paths_for_authoritative(
        &self,
        workspace_id: &WorkspaceId,
    ) -> Option<crate::disk::paths::RuntimePaths> {
        self.runtime_paths_for_workspace(workspace_id.clone()).ok()
    }

    fn focus_restore_target(
        &self,
        session_name: &str,
        workspace_id: Option<&WorkspaceId>,
    ) -> Option<PaneId> {
        let mut viewed = self
            .client_view(ClientFocusOptions {
                session_name: Some(session_name.to_owned()),
                command_timeout: None,
            })
            .map(|view| view.viewed_panes)
            .ok()?;
        viewed.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        viewed.dedup();
        let [pane] = viewed.as_slice() else {
            return None;
        };
        let panes = match workspace_id {
            Some(workspace_id) => self
                .topology_panes_for_workspace(
                    session_name,
                    workspace_id,
                    Some(crate::utils::time::unix_now_ms()),
                    super::super::COMMAND_TIMEOUT,
                )
                .ok()?,
            None => self
                .raw_listed_panes(session_name, super::super::COMMAND_TIMEOUT)
                .ok()?
                .into_iter()
                .map(PaneTopologyPane::from)
                .collect(),
        };
        panes.iter().find_map(|candidate| {
            (candidate.is_live_terminal() && parse_zellij_raw(pane) == Some(candidate.id))
                .then_some(pane.clone())
        })
    }

    fn restore_attached_client_focus(
        &self,
        session_name: &str,
        workspace_id: &WorkspaceId,
        restore: &PaneId,
    ) -> Result<()> {
        let pane_id = parse_zellij_raw(restore).ok_or_else(|| {
            output_error(format!("focus restore pane `{restore}` has no terminal id"))
        })?;
        let tab_position = self
            .raw_listed_panes(session_name, super::super::COMMAND_TIMEOUT)?
            .into_iter()
            .map(PaneTopologyPane::from)
            .find(|pane| pane.id == pane_id && pane.is_live_terminal())
            .map(|pane| pane.tab_position)
            .ok_or_else(|| {
                output_error(format!("focus restore pane `{restore}` is no longer live"))
            })?;
        let runtime = self.runtime_paths_for_workspace(workspace_id.clone())?;
        execute_focus_restoration(
            self,
            &runtime,
            session_name,
            restore,
            Some(tab_position),
            crate::mux::focus_anchor::FocusDispatchRetries {
                attempts: super::FOCUS_RESTORE_ATTEMPTS,
                delay: super::FOCUS_RESTORE_RETRY_DELAY,
            },
        )
        .map_err(output_error)
    }

    fn move_new_tab_after(&self, session: &str, anchor: &PaneId) -> Result<()> {
        ensure_pane_backend(anchor, MuxName::Zellij)?;
        let panes: Vec<PaneTopologyPane> = self
            .raw_listed_panes(session, RECONCILE_LIST_TIMEOUT)?
            .into_iter()
            .map(Into::into)
            .collect();
        let anchor_id = parse_zellij_raw(anchor)
            .ok_or_else(|| output_error(format!("tab anchor `{anchor}` has no terminal id")))?;
        let anchor_position = panes
            .iter()
            .find(|pane| pane.id == anchor_id && pane.is_live_terminal())
            .map(|pane| pane.tab_position)
            .ok_or_else(|| {
                output_error(format!(
                    "tab anchor `{anchor}` is absent from session `{session}`"
                ))
            })?;
        let tab_count = self.list_tabs(session)?.len() as u64;
        let last_position = tab_count.saturating_sub(1);
        let new_pane_id = panes
            .iter()
            .find(|pane| {
                pane.tab_position == last_position
                    && pane.is_live_terminal()
                    && !is_sidebar_pane(pane)
            })
            .map(|pane| pane.id)
            .ok_or_else(|| output_error("new tab has no live work pane"))?;
        let new_pane = PaneId::from(ZellijPaneId::Terminal(new_pane_id));
        let new_tab_id = self.tab_id_for_pane(session, &new_pane)?;
        let move_count = moves_to_place_after(anchor_position, tab_count);
        for completed in 0..move_count {
            self.zellij_action(session)
                .args(["move-tab", "left", "--tab-id", &new_tab_id.to_string()])
                .run()?;
            let expected_position = last_position - completed - 1;
            let moved = confirm_tab_action(|| {
                Ok(self
                    .raw_listed_panes(session, RECONCILE_LIST_TIMEOUT)?
                    .into_iter()
                    .map(PaneTopologyPane::from)
                    .find(|pane| pane.id == new_pane_id && pane.is_live_terminal())
                    .is_some_and(|pane| pane.tab_position == expected_position))
            })?;
            if !moved {
                return Err(output_error(
                    "new tab did not move to the requested position",
                ));
            }
        }
        Ok(())
    }

    fn run_new_tab_confirmed(&self, session: &str, args: &[String], tab_name: &str) -> Result<u64> {
        let tabs = self.list_tabs(session)?;
        let config = crate::config::MachineConfig::load_lenient();
        let theme = &config.theme;
        let named =
            |tab: &RawTab| crate::theme::strip_status_glyph_suffix(&tab.name, theme) == tab_name;
        // Zellij numbers a new tab after the highest live id, so a tab closed
        // mid-call can hand its id over: an id held under another name is new.
        let before = tabs
            .iter()
            .filter(|tab| named(tab))
            .map(|tab| tab.tab_id)
            .collect::<BTreeSet<_>>();
        let confirm = |tabs: &[RawTab], hint: Option<u64>| -> Result<Option<u64>> {
            let candidates = tabs
                .iter()
                .filter(|tab| named(tab) && !before.contains(&tab.tab_id))
                .collect::<Vec<_>>();
            let tab = match candidates.as_slice() {
                [] => return Ok(None),
                [tab] => tab,
                _ => candidates
                    .iter()
                    .find(|tab| Some(tab.tab_id) == hint)
                    .ok_or_else(|| {
                        output_error(format!(
                            "new-tab '{tab_name}' is ambiguous: multiple new namesakes"
                        ))
                    })?,
            };
            self.wait_for_tab_materialized(session, tab)
                .inspect_err(|_| self.close_unconfirmed_tab(session, tab.tab_id))?;
            Ok(Some(tab.tab_id))
        };
        let mut hint = None;
        for attempt in 0..super::NEW_TAB_ATTEMPTS {
            if attempt > 0
                && let Some(tab_id) = confirm(&self.list_tabs(session)?, hint)?
            {
                return Ok(tab_id);
            }
            let output = self
                .zellij_action(session)
                .args(args.iter().cloned())
                .run()?;
            hint = String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<u64>()
                .ok();
            let deadline = Instant::now() + super::NEW_TAB_CONFIRM_WINDOW;
            loop {
                if let Some(tab_id) = confirm(&self.list_tabs(session)?, hint)? {
                    return Ok(tab_id);
                }
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(super::NEW_TAB_CONFIRM_STEP);
            }
        }
        Err(output_error(format!(
            "new-tab '{tab_name}' did not appear after {} attempts",
            super::NEW_TAB_ATTEMPTS
        )))
    }

    fn record_new_tab(
        &self,
        runtime: &RuntimePaths,
        session: &str,
        tab_id: u64,
        base: &str,
    ) -> Result<()> {
        tab_owner::update(runtime, session, |tabs| {
            match self.raw_listed_panes(session, super::super::COMMAND_TIMEOUT) {
                Ok(listed) if !listed.is_empty() => {
                    record_tab_birth(tabs, tab_id, base, &listed);
                    return Ok(true);
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(session, tab_id, error = %err, "could not resolve tab founders");
                }
            }
            tabs.insert(
                tab_id,
                TabOwnerRecord {
                    base: base.to_owned(),
                    founders: Vec::new(),
                },
            );
            Ok(true)
        })
    }

    pub(super) fn record_layout_tab_owners(
        &self,
        opts: &SidebarPaneOptions,
        daemon: Option<&DaemonView>,
    ) -> Result<()> {
        let outcomes = self.confirm_resume_tabs(&opts.session_name, &opts.resume_tabs);
        let labels = opts
            .resume_tabs
            .iter()
            .zip(outcomes)
            .filter(|(_, outcome)| outcome.is_ok())
            .map(|(tab, _)| tab.label.as_str())
            .chain(daemon.map(|view| view.name.as_str()))
            .collect::<BTreeSet<_>>();
        if labels.is_empty() {
            return Ok(());
        }
        let runtime = self.runtime_paths_for_workspace(opts.workspace_id.clone())?;
        let config = crate::config::MachineConfig::load_lenient();
        tab_owner::update(&runtime, &opts.session_name, |owners| {
            let panes = self.raw_listed_panes(&opts.session_name, super::super::COMMAND_TIMEOUT)?;
            let tabs = panes
                .iter()
                .filter_map(|pane| {
                    let id = pane.tab_id?;
                    let base = crate::theme::strip_status_glyph_suffix(
                        pane.tab_name.as_deref()?,
                        &config.theme,
                    );
                    labels.contains(base).then_some((id, base))
                })
                .collect::<BTreeMap<_, _>>();
            if tabs.is_empty() {
                return Ok(false);
            }
            for (id, base) in tabs {
                record_tab_birth(owners, id, base, &panes);
            }
            Ok(true)
        })
    }

    fn close_unconfirmed_tab(&self, session: &str, tab: u64) {
        // Only a new named tab proven by topology reaches cleanup.
        if let Err(error) = self
            .zellij_action(session)
            .args(["close-tab", "--tab-id", &tab.to_string()])
            .run()
        {
            tracing::warn!(%session, tab, %error, "could not close unconfirmed tab");
        }
    }

    fn wait_for_tab_materialized(&self, session: &str, tab: &RawTab) -> Result<()> {
        let mut materialized = tab.selectable_tiled_panes_count > 0;
        let deadline = Instant::now() + super::NEW_TAB_MATERIALIZE_WINDOW;
        loop {
            if materialized {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(output_error(format!(
                    "new-tab '{}' (id {}) appeared but its layout panes did not materialize",
                    tab.name, tab.tab_id,
                )));
            }
            std::thread::sleep(super::NEW_TAB_MATERIALIZE_STEP);
            materialized = self.list_tabs(session)?.iter().any(|current| {
                current.tab_id == tab.tab_id && current.selectable_tiled_panes_count > 0
            });
        }
    }

    pub(super) fn list_tabs(&self, session: &str) -> Result<Vec<RawTab>> {
        let spec = self
            .zellij_action(session)
            .args(["list-tabs", "--json", "--panes"]);
        self.retry_action_reply(
            session,
            spec,
            super::super::COMMAND_TIMEOUT,
            false,
            "list-tabs returned no array on every attempt",
            |stdout| {
                if is_transient_list_reply(stdout) {
                    return None;
                }
                let tabs = serde_json::from_slice::<Vec<RawTab>>(stdout)
                    .map_err(|err| output_error(format!("parsing list-tabs JSON: {err}")));
                if matches!(&tabs, Ok(tabs) if tabs.is_empty()) {
                    return None;
                }
                Some(tabs)
            },
        )
    }

    /// The viewport a CLI floating pane opens over: the one every viewed tab
    /// shares, since the pane lands in the last-active client's tab and the
    /// listing cannot say which that is. One bounded attempt, not the retrying
    /// [`Self::list_tabs`]; `None` when no tab is viewed, the viewed tabs
    /// disagree, a size is zero, or the read fails.
    fn popup_area(&self, session: &str) -> Option<PopupArea> {
        let output = self
            .zellij_action(session)
            .args(["list-tabs", "--json"])
            .run_with_timeout(crate::mux::popup::AREA_READ_TIMEOUT)
            .ok()?;
        let tabs = serde_json::from_slice::<Vec<RawTab>>(&output.stdout).ok()?;
        let mut viewed = tabs.iter().filter(|tab| tab.active).map(|tab| PopupArea {
            cols: tab.viewport_columns,
            rows: tab.viewport_rows,
        });
        let area = viewed.next()?;
        (area.cols > 0 && area.rows > 0 && viewed.all(|other| other == area)).then_some(area)
    }
}

/// Each live tab's name and its work panes: the terminal panes still running,
/// besides the sidebar and floating overlays.
pub(super) fn live_tab_shapes(
    panes: &[RawListedPane],
    theme: &crate::config::ThemeConfig,
) -> Vec<ResumeTabShape> {
    let mut tabs: Vec<(u64, ResumeTabShape)> = Vec::new();
    for pane in panes {
        let (Some(tab), Some(name)) = (pane.tab_id.or(pane.tab_position), pane.tab_name.as_deref())
        else {
            continue;
        };
        let work = usize::from(
            !pane.is_plugin
                && !pane.is_floating
                && !pane.exited
                && pane.title.as_deref() != Some(crate::pane::SIDEBAR_CHROME_TITLE),
        );
        match tabs.iter_mut().find(|(id, _)| *id == tab) {
            Some((_, shape)) => shape.panes += work,
            None => tabs.push((
                tab,
                ResumeTabShape {
                    name: crate::theme::strip_status_glyph_suffix(name, theme).to_owned(),
                    panes: work,
                },
            )),
        }
    }
    tabs.into_iter().map(|(_, shape)| shape).collect()
}

impl MuxBackend for ZellijBackend {
    fn open_popup(&self, request: &crate::mux::PopupRequest) -> Result<()> {
        let already_open = self
            .list_panes(PaneListOptions {
                session_name: Some(request.session_name.clone()),
                ..Default::default()
            })
            .is_ok_and(|listing| {
                listing
                    .panes
                    .iter()
                    .any(|pane| pane.is_floating && pane.title.as_deref() == Some("rimz palette"))
            });
        if already_open {
            return Ok(());
        }
        let area = self.popup_area(&request.session_name);
        let [width, height] = PopupSize::resolve(&request.size, area).words();
        self.zellij_action(&request.session_name)
            .args([
                "new-pane",
                "--floating",
                "--close-on-exit",
                "--name",
                "rimz palette",
                "--width",
                &width,
                "--height",
                &height,
                "--cwd",
            ])
            .arg(request.cwd.to_string_lossy())
            .arg("--")
            .arg(&request.program)
            .args(&request.args)
            .run()
            .map(|_| ())
    }

    fn view_geometry(
        &self,
        session: &str,
        anchor: &PaneId,
        timeout: Duration,
    ) -> Result<Option<ViewGeometry>> {
        let Some(listed) = self.listed_view_panes(session, anchor, timeout)? else {
            return Ok(None);
        };
        let mut panes = Vec::new();
        for pane in listed
            .into_iter()
            .filter(|pane| !pane.is_plugin && !pane.is_floating)
        {
            if pane.is_fullscreen || pane.is_suppressed {
                return Ok(None);
            }
            let Some(rect) = Self::pane_rectangle(&pane) else {
                return Ok(None);
            };
            panes.push(rect);
        }
        Ok(Some(ViewGeometry { panes, gap: 0 }))
    }

    fn pane_content_size(
        &self,
        pane: &PaneId,
        session: Option<&str>,
        timeout: Duration,
    ) -> Result<Option<crate::mux::PaneContentSize>> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let id = ZellijPaneId::try_from(pane)
            .ok()
            .and_then(ZellijPaneId::terminal_id)
            .ok_or_else(|| output_error(format!("pane `{pane}` is not a terminal pane")))?;
        let session = self.resolve_session(session)?;
        let Some(listed) = self
            .raw_listed_panes(&session, timeout)?
            .into_iter()
            .find(|candidate| !candidate.is_plugin && candidate.id == id)
        else {
            return Ok(None);
        };
        let (Some(rows), Some(cols)) = (listed.pane_content_rows, listed.pane_content_columns)
        else {
            return Err(output_error(format!(
                "pane `{pane}` has no content geometry"
            )));
        };
        Ok(Some(crate::mux::PaneContentSize { rows, cols }))
    }

    fn name(&self) -> MuxName {
        MuxName::Zellij
    }

    fn ensure_session(&self, _opts: &SessionOptions) -> Result<()> {
        // Zellij creates sessions lazily, and `open_sidebar` owns first birth
        // by rendering the session from a layout (Zellij applies a layout only
        // at session creation). There is nothing to pre-create here.
        Ok(())
    }

    fn attach_command(&self, name: &str, config: &crate::config::MultiplexerConfig) -> CommandSpec {
        self.cmd()
            .without_mux_context()
            .args(["attach".to_owned(), name.to_owned(), "options".to_owned()])
            .args(super::zellij_client_options_args(&config.zellij))
    }

    fn attach_may_drop_early(&self) -> bool {
        // Zellij #5630 retires client ids instead of reusing a recently removed one.
        self.version()
            .ok()
            .as_deref()
            .and_then(super::parse_version)
            .is_some_and(|version| version < (0, 46, 0))
    }

    fn attach_existing_command(&self, name: &str) -> CommandSpec {
        self.existing_attach_with_style(
            name,
            crate::config::MachineConfig::load_lenient().room.style,
        )
    }

    fn attach_readonly_command(&self, name: &str) -> CommandSpec {
        // Zellij has no read-only attach; broadcast ttyd drops all client input.
        self.attach_existing_command(name)
    }

    fn detach(&self, _name: &str) -> Result<()> {
        // Zellij detaches a client of the caller's own session, whatever room
        // `_name` is: naming another session would detach someone else's.
        let session = self.resolve_session(None)?;
        self.zellij_action(&session).arg("detach").run().map(|_| ())
    }

    fn kill_session(&self, name: &str) -> Result<()> {
        self.delete_session(name)
    }

    fn list_sessions_within(&self, timeout: std::time::Duration) -> Result<Vec<String>> {
        let spec = self.cmd().arg("list-sessions");
        let listing = super::session::session_listing(&spec, timeout)?;
        // Output lines look like `name [Created Ns ago]` for live sessions, or
        // `name [Created Ns ago] (EXITED - attach to resurrect)` for stopped
        // sessions. `list_sessions` is the live-session set used by `rimz list`
        // and `rimz reload`, so filter resurrectable corpses out here.
        let mut sessions = listing
            .lines()
            .filter_map(live_session_name_from_line)
            .collect::<Vec<_>>();
        self.check_unlisted_sockets(&spec, &mut sessions)?;
        Ok(sessions)
    }

    fn session_liveness(&self, name: &str) -> Result<SessionLiveness> {
        self.session_state_checked(name)
    }

    fn server_socket_name(&self, name: &str) -> Option<String> {
        let spec = self.cmd();
        super::session_index::session_id_for_spec(&spec, name).filter(|id| id != name)
    }

    fn cached_pane_roster(
        &self,
        session: &str,
        workspace_id: &WorkspaceId,
    ) -> Option<CachedPaneRoster> {
        let runtime = self.runtime_paths_for_authoritative(workspace_id)?;
        let cache = Self::fresh_cached_topology(
            &runtime,
            session,
            crate::utils::time::unix_now_ms(),
            None,
        )?;
        Some(CachedPaneRoster {
            pane_ids: cache
                .panes
                .into_iter()
                .filter(|pane| !pane.is_plugin)
                .map(|pane| PaneId::from(pane.native_id()))
                .collect(),
            observed_at_ms: cache.produced_at_ms,
        })
    }

    fn cached_client_view(
        &self,
        runtime: &RuntimePaths,
        session: &str,
    ) -> Option<(u64, ClientView)> {
        super::pane_topology::read_fresh_cached_client_view(
            runtime,
            session,
            crate::utils::time::unix_now_ms(),
        )
    }

    fn list_panes(&self, opts: PaneListOptions) -> Result<PaneListing> {
        let timeout = opts
            .command_timeout
            .unwrap_or(super::super::COMMAND_TIMEOUT);
        let session_name = opts.session_name.unwrap_or_default();
        let (mut cache, authoritative) = self.read_topology(
            (!session_name.is_empty()).then_some(session_name.as_str()),
            opts.runtime_paths.as_ref(),
            opts.workspace_id.as_ref(),
            opts.min_topology_produced_at_ms,
            opts.consistency,
            timeout,
        )?;
        // Zellij 0.46+ unloads non-shared plugins as soon as the last client
        // detaches, before the plugin can publish an empty client list. Drop
        // older non-empty pushed client views so the producer's periodic pull
        // falls back to live `list-clients` and resolves full detach instead
        // of trusting a frozen client snapshot for `PRESENCE_STAMP_FRESH`.
        if !authoritative
            && cache
                .clients
                .as_ref()
                .is_some_and(super::pane_topology::TopologyClients::is_non_empty)
            && crate::utils::time::unix_now_ms().saturating_sub(cache.produced_at_ms)
                > super::CLIENT_SCOPED_CACHED_CLIENTS_FRESH.as_millis() as u64
            && self.unloads_plugins_without_clients()
        {
            cache.clients = None;
            cache.focused_pane = None;
        }
        let runtime = opts
            .runtime_paths
            .or_else(|| {
                opts.workspace_id
                    .and_then(|id| self.runtime_paths_for_workspace(id).ok())
            })
            .or_else(|| self.runtime_paths_for_session(&cache.session_name).ok());
        Ok(cache.into_pane_listing_with_views(session_name, authoritative, runtime.as_ref()))
    }

    fn client_view(&self, opts: ClientFocusOptions) -> Result<ClientView> {
        let timeout = opts
            .command_timeout
            .unwrap_or(super::super::COMMAND_TIMEOUT);
        let session = self.resolve_session(opts.session_name.as_deref())?;
        let spec = self.zellij_action(&session).arg("list-clients");
        let runtime = self.runtime_paths_for_session(&session).ok();
        self.retry_action_reply(
            &session,
            spec,
            timeout,
            false,
            "`list-clients` returned no header on every attempt",
            |stdout| {
                tracing::debug!(
                    session = %session,
                    stdout = ?String::from_utf8_lossy(stdout),
                    "zellij list-clients sample",
                );
                parse_client_view(stdout, |id| {
                    runtime.as_ref().and_then(|runtime| {
                        super::pane_topology::read_client_input_ms(runtime, &session, id)
                    })
                })
                .map(|mut view| {
                    view.presence.client_modes = super::pane_topology::read_client_modes(
                        runtime.as_ref(),
                        &session,
                        &view.clients,
                    );
                    Ok(view)
                })
            },
        )
    }

    fn split_pane(&self, opts: SplitPaneOptions) -> Result<Option<PaneId>> {
        let target = opts.target;
        // Resolved once, before anything is spawned: the split and both of its
        // focus helpers address this one session.
        let session = self.resolve_session(target.session_name())?;
        // Workspace-scoped focus restoration belongs to a target that names
        // the room; the caller's own session may be another room's.
        let focus_workspace = target
            .session_name()
            .and(opts.env.get(crate::workspace::ENV_WORKSPACE_ID))
            .and_then(|value| value.parse::<WorkspaceId>().ok());
        let target_pane = target.pane_id();
        let mut spec = self.zellij_action(&session).arg("new-pane");
        if let Some(target_pane) = target_pane {
            ensure_pane_backend(target_pane, MuxName::Zellij)?;
            let pane_id = ZellijPaneId::try_from(target_pane)
                .map_err(output_error)?
                .terminal_id()
                .ok_or_else(|| {
                    output_error(format!(
                        "target pane `{target_pane}` is not a terminal pane"
                    ))
                })?;
            spec = spec.env("ZELLIJ_PANE_ID", pane_id.to_string());
        }
        let anchored_stack = opts.placement == SplitPlacement::Stacked && target_pane.is_some();
        let directional_session_pane = matches!(
            (&target, opts.placement),
            (
                SplitTarget::SessionPane { .. },
                SplitPlacement::Directional(_) | SplitPlacement::Rejoin(_)
            )
        );
        let no_focus = (!opts.focus || directional_session_pane) && self.supports_no_focus();
        let focus_spawned = opts.focus && no_focus;
        let restore = (!opts.focus && !no_focus)
            .then(|| self.focus_restore_target(&session, focus_workspace.as_ref()))
            .flatten();
        match opts.placement {
            SplitPlacement::Stacked => {
                spec = spec.arg("--stacked");
                if anchored_stack && !no_focus {
                    spec = spec.arg("--near-current-pane");
                }
            }
            SplitPlacement::Directional(direction) | SplitPlacement::Rejoin(direction) => {
                spec = spec.args(["--direction", split_direction(direction)]);
            }
        }
        // The CLI pane context anchors a spawn only under `--no-focus`: a
        // focus-taking directional spawn splits the last-active client's
        // focused pane, whatever `ZELLIJ_PANE_ID` and `--tab-id` name. On
        // 0.45+ a directional session-pane split is therefore always spawned
        // unfocused, and a focus-taking one jumps to the pane it made. On 0.44
        // an anchored stack uses `--near-current-pane` and lets
        // `ZELLIJ_PANE_ID` imply the tab; directional spawns silently no-op
        // with that flag and keep resolving a stable tab id, which places a
        // focus-taking one beside the client's focused pane in that tab.
        if let (
            SplitTarget::SessionPane {
                session_name,
                pane_id,
            },
            SplitPlacement::Directional(_) | SplitPlacement::Rejoin(_),
        ) = (&target, opts.placement)
            && !no_focus
        {
            let tab_id = self.tab_id_for_pane(session_name, pane_id)?;
            spec = spec.args(["--tab-id".to_owned(), tab_id.to_string()]);
        }
        if no_focus {
            spec = spec.arg("--no-focus");
        }
        if opts.close_on_exit {
            spec = spec.arg("--close-on-exit");
        }
        let title = opts
            .title
            .map(|title| title.as_str().to_owned())
            .or_else(|| {
                opts.command.as_ref().map_or_else(
                    || Some(crate::proc::shell_pane_name()),
                    |command| super::pane_short_name(command),
                )
            });
        if let Some(title) = title {
            spec = spec.args(["--name".to_owned(), title]);
        }
        if let Some(cwd) = opts.cwd {
            spec = spec.args(["--cwd".to_owned(), cwd]);
        }
        if let Some(command) = opts.command {
            // Zellij's `new-pane` has no env flag, so inject the requested vars
            // through an `env KEY=VALUE …` prefix — the cross-backend match for
            // tmux's native `-e` (see the backend env-injection parity tests).
            let command = env_prefixed(&opts.env, command);
            if let Some((program, args)) = command.split_first() {
                spec = spec
                    .args(["--".to_owned(), program.clone()])
                    .args(args.iter().cloned());
            }
        }
        let spawned = spec.run()?;
        let created = super::raw_pane::parse_new_pane_id(&String::from_utf8_lossy(&spawned.stdout))
            .map(PaneId::from);
        if focus_spawned {
            // The pane is running, so a lost jump never fails the split. The
            // jump is bare: a focus intent naming a pane no renderer has
            // observed yet is invalidated, and a renderer that clears it
            // before dispatch cancels the jump.
            match &created {
                Some(created) => {
                    if let Err(err) = self.focus_pane(created, Some(&session)) {
                        tracing::debug!(error = %err, "split opened; focusing it failed");
                    }
                }
                None => tracing::debug!("split opened; zellij printed no pane id to focus"),
            }
        }
        if !no_focus {
            self.restore_background_split_focus(
                opts.placement,
                opts.focus,
                &session,
                focus_workspace,
                target_pane,
                restore.as_ref(),
            );
        }
        Ok(created)
    }

    fn append_companion_pane(
        &self,
        mut opts: SplitPaneOptions,
    ) -> std::result::Result<CompanionPaneAppend, CompanionAppendErr> {
        let SplitTarget::SessionPane {
            session_name,
            pane_id,
        } = &opts.target
        else {
            return Ok(CompanionPaneAppend::Full);
        };
        let session = session_name.clone();
        if !self.supports_no_focus() {
            return Ok(CompanionPaneAppend::Full);
        }
        let Some(target) = self
            .companion_append_target(&session, pane_id, super::super::COMMAND_TIMEOUT)
            .map_err(CompanionAppendErr::BeforeSpawn)?
        else {
            return Ok(CompanionPaneAppend::Full);
        };
        opts.target = SplitTarget::SessionPane {
            session_name: session,
            pane_id: target,
        };
        opts.placement = SplitPlacement::Stacked;
        opts.focus = false;
        self.split_pane(opts).map_err(CompanionAppendErr::Spawn)?;
        Ok(CompanionPaneAppend::Opened)
    }

    fn focus_pane(&self, pane: &PaneId, session: Option<&str>) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let target = ZellijPaneId::try_from(pane)
            .map_err(output_error)?
            .action_target();
        // `focus-pane-id <raw>` first ships in Zellij 0.44.1, one reason the
        // floor sits above 0.44.0.
        let session = self.resolve_session(session)?;
        let spec = self.zellij_action(&session).arg("focus-pane-id");
        spec.arg(target).run().map(|_| ())
    }

    fn toggle_fullscreen(&self, pane: &PaneId, session: Option<&str>) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let session =
            session.ok_or_else(|| output_error("fullscreen toggle requires a session name"))?;
        self.broadcast_presence_pipe(session, super::PRESENCE_TOGGLE_FULLSCREEN_PIPE, pane.raw())
    }

    fn nudge_sidebar_width(
        &self,
        session: &str,
        pane: &PaneId,
        current_cols: u16,
        target_cols: u16,
    ) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        if current_cols == target_cols {
            return Ok(());
        }
        let target = ZellijPaneId::try_from(pane)
            .map_err(output_error)?
            .action_target();
        self.resize_sidebar_step(
            session,
            &target,
            if current_cols < target_cols {
                "increase"
            } else {
                "decrease"
            },
        )
    }

    fn record_sidebar_width_default(&self, _session: &str, _cols: u16) -> Result<()> {
        // Zellij birth layouts read the room-runtime override when generated.
        Ok(())
    }

    fn require_pane_in_session(&self, pane: &PaneId, session: &str) -> Result<()> {
        let held = self
            .raw_listed_panes(session, super::super::COMMAND_TIMEOUT)
            .map(|listed| {
                listed
                    .into_iter()
                    .map(PaneTopologyPane::from)
                    .filter(PaneTopologyPane::holds_terminal)
                    .map(|pane| PaneId::from(pane.native_id()))
            });
        crate::mux::require_held_pane(pane, session, held)
    }

    fn capture_pane(
        &self,
        pane: &PaneId,
        session: &str,
        lines: Option<u16>,
        ansi: bool,
    ) -> Result<PaneCapture> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let target = ZellijPaneId::try_from(pane)
            .map_err(output_error)?
            .action_target();
        let mut spec = self.zellij_action(session).arg("dump-screen");
        if ansi {
            spec = spec.arg("-a");
        }
        if lines.is_some() {
            // The `-f`/`--full` flag dumps the entire scrollback. Zellij does
            // not expose a "last N lines" cap at the CLI level, so any non-None
            // request maps onto "include scrollback" before the shared tail cut.
            spec = spec.arg("-f");
        }
        spec = spec.args(["-p".to_owned(), target]);
        let raw_text = self.retry_action_reply(
            session,
            spec,
            super::super::COMMAND_TIMEOUT,
            true,
            "`dump-screen` returned nothing on every attempt",
            |stdout| {
                if stdout.is_empty() {
                    return None;
                }
                Some(Ok(String::from_utf8_lossy(stdout).into_owned()))
            },
        )?;
        let (raw_text, lines) = crate::mux::capture_tail(raw_text, lines);
        Ok(PaneCapture {
            pane_id: pane.clone(),
            raw_text,
            lines,
        })
    }

    fn send_keys(&self, pane: &PaneId, session: &str, text: &str) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let target = ZellijPaneId::try_from(pane)
            .map_err(output_error)?
            .action_target();
        self.zellij_action(session)
            .args(["write-chars", "--pane-id", &target, "--", text])
            .run()
            .map(|_| ())
    }

    fn send_key(&self, pane: &PaneId, session: &str, key: NamedKey) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let target = ZellijPaneId::try_from(pane)
            .map_err(output_error)?
            .action_target();
        let bytes = key.write_bytes().iter().map(u8::to_string);
        self.zellij_action(session)
            .args(["write", "--pane-id", &target])
            .args(bytes)
            .run()
            .map(|_| ())
    }

    fn paste_text(&self, pane: &PaneId, session: &str, text: &str) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let payload = paste_payload(text);
        let target = ZellijPaneId::try_from(pane)
            .map_err(output_error)?
            .action_target();
        // Chunk the complete byte stream so small pastes remain one command.
        let bytes = BRACKET_PASTE_OPEN
            .bytes()
            .chain(payload.bytes())
            .chain(BRACKET_PASTE_CLOSE.bytes())
            .collect::<Vec<_>>();
        for chunk in bytes.chunks(super::ZELLIJ_WRITE_CHUNK) {
            if let Err(err) = self
                .zellij_action(session)
                .args(["write", "--pane-id", &target])
                .args(chunk.iter().map(u8::to_string))
                .run()
            {
                let _ = self
                    .zellij_action(session)
                    .args(["write", "--pane-id", &target])
                    .args(BRACKET_PASTE_CLOSE.bytes().map(|byte| byte.to_string()))
                    .run();
                return Err(err);
            }
        }
        Ok(())
    }

    fn open_sidebar(&self, opts: &SidebarPaneOptions, daemon: Option<&DaemonView>) -> Result<()> {
        // Zellij places a left pane only at session birth, so the sidebar is
        // injected only by (re)creating the session from a layout. `daemon`, when
        // present, leads the session (born first through 0.45.x, or born after
        // the focused tab and moved left to position 0 while detached on 0.46+):
        //   - Absent: first birth.
        //   - Exited: `attach` would resurrect a stale serialized layout (wrong
        //             geometry, suspended command panes), so delete and rebirth.
        //   - Live: launch reaches this only when an in-place add into a tab
        //             without a sidebar deferred because no client is attached,
        //             and a detached screen drops that mount. A sidebar-less
        //             rimz session is non-functional, so rebirth it.
        match self.session_state(&opts.session_name) {
            SessionLiveness::Absent => self.create_session_with_sidebar(opts, daemon),
            SessionLiveness::Exited => {
                self.delete_session(&opts.session_name)?;
                self.create_session_with_sidebar(opts, daemon)
            }
            SessionLiveness::Live => {
                match self.inspect_session_panes(&opts.session_name, &opts.workspace_id) {
                    Ok(()) => {
                        self.delete_session(&opts.session_name)?;
                        self.create_session_with_sidebar(opts, daemon)
                    }
                    Err(err) => {
                        tracing::warn!(
                            session = %opts.session_name,
                            tags.operation = "zellij.room_inspect",
                            error = &err as &dyn std::error::Error,
                            "live zellij room could not be inspected; leaving it untouched",
                        );
                        Err(err)
                    }
                }
            }
        }
    }

    fn probe_session_health(&self, name: &str) -> Result<SessionHealth> {
        Ok(match self.session_state(name) {
            // Nothing to attach to — a fresh birth will produce a clean room.
            SessionLiveness::Absent => SessionHealth::Healthy,
            // Even a plain `attach` would resurrect a serialized, suspended layout.
            SessionLiveness::Exited => SessionHealth::Stuck,
            SessionLiveness::Live => self.live_session_health(name),
        })
    }

    fn ensure_clean_session(
        &self,
        opts: &SidebarPaneOptions,
        daemon: Option<&DaemonView>,
    ) -> Result<SessionHealth> {
        let state = self.session_state(&opts.session_name);
        // A stale topology cache is not evidence that a live room is stuck, but
        // a direct native listing must answer before attach. Its payload is not
        // used as topology truth here.
        if matches!(state, SessionLiveness::Live) {
            return Ok(self.live_session_health(&opts.session_name));
        }
        // Absent → first birth; Exited → delete and rebirth from the layout so
        // the room comes up clean and RUNNING (with serialization off, a rebirth
        // can never resurrect). A rebirth that still fails to talk to Zellij
        // reads as Stuck so the caller runs or reports the reset path; a
        // command that outlived its deadline is refused instead, since a reset
        // would drive more commands at the same wedged binary.
        let rebirth = || -> Result<()> {
            if !matches!(state, SessionLiveness::Absent) {
                self.delete_session(&opts.session_name)?;
            }
            self.create_session_with_sidebar(opts, daemon)
        };
        match rebirth() {
            Ok(()) => Ok(SessionHealth::Reborn),
            Err(
                err @ (MuxErr::SocketPathTooLong { .. }
                | MuxErr::SocketPathReportedTooLong { .. }
                | MuxErr::Timeout { .. }),
            ) => Err(err),
            Err(err) => {
                tracing::warn!(
                    session = %opts.session_name,
                    tags.operation = "zellij.session_rebirth",
                    error = &err as &dyn std::error::Error,
                    "session rebirth failed; a destructive reset is required",
                );
                Ok(SessionHealth::Stuck)
            }
        }
    }

    fn purge_resurrection_cache(&self, name: &str) -> Vec<PathBuf> {
        // `delete-session --force` already drops the serialized session, but a
        // crashed server can leave the cache behind with no live session to
        // delete, so reset removes it directly as well.
        let spec = self.cmd();
        let Some(cache_dir) = super::session_index::zellij_cache_dir_for_spec(&spec) else {
            return Vec::new();
        };
        let session_id = super::session_index::session_id_for_spec(&spec, name);
        super::session::purge_zellij_session_cache_in(&cache_dir, name, session_id.as_deref())
    }

    fn resurrection_cache_paths(&self, name: &str) -> Option<(PathBuf, Vec<PathBuf>)> {
        let spec = self.cmd();
        let cache_dir = super::session_index::zellij_cache_dir_for_spec(&spec)?;
        let session_id = super::session_index::session_id_for_spec(&spec, name);
        let paths =
            super::session::zellij_session_cache_paths_in(&cache_dir, name, session_id.as_deref());
        (!paths.is_empty()).then_some((cache_dir, paths))
    }

    fn reconcile_sidebars(
        &self,
        opts: &SidebarPaneOptions,
        live: &dyn SidebarLivenessSource,
        scope: ReconcileScope,
    ) -> Result<SidebarRecovery> {
        let SidebarListing {
            client_view,
            mut panes,
            live,
            views,
        } = self.sidebar_listing(&opts.session_name, &opts.workspace_id, live)?;
        let viewed_tabs: HashSet<u64> = client_view
            .clients
            .iter()
            .filter_map(|client| {
                let id = ZellijPaneId::try_from(&client.pane_id).ok()?;
                panes
                    .iter()
                    .find(|pane| pane.native_id() == id)?
                    .stable_tab_id
            })
            .collect();
        for pane in &mut panes {
            pane.tab_viewed = pane
                .stable_tab_id
                .is_some_and(|id| viewed_tabs.contains(&id));
        }
        let restoration = client_restoration_target(&panes, &client_view);
        let plan = super::super::plan_reconcile(&views, &live, scope);
        let planned_closes = plan.close_panes();
        // Bare reload's pass repairs no geometry of a sidebar it did not add.
        let off_spec = if scope == ReconcileScope::MountMissing {
            Vec::new()
        } else {
            off_spec_sidebars(&panes, &planned_closes, Some(opts.target), opts.max_percent)
        };
        if plan.is_empty() && off_spec.is_empty() {
            return Ok(SidebarRecovery::default());
        }

        let mut report = SidebarRecovery::default();
        // A detached screen can drop the mount while leaving its serve pair
        // alive. Closes remain safe, but adds and geometry actions must defer.
        let detached = (plan.has_adds() || !off_spec.is_empty())
            && !self.session_has_attached_client(&opts.session_name);
        if !detached {
            for (tab_id, raw_id) in &off_spec {
                repair_sidebar_geometry(self, opts, *tab_id, *raw_id, &viewed_tabs, &mut report)?;
            }
        } else {
            report.deferred += off_spec.len();
        }
        let build = sidebar_build_identity(opts)?;
        let mut replacements = Vec::new();
        let failure = execute_reconcile_plan(
            plan,
            &mut report,
            detached,
            |view, replacing| {
                let tab_id = view.parse::<u64>().map_err(|err| {
                    output_error(format!("invalid sidebar tab id `{view}`: {err}"))
                })?;
                let added = self.add_sidebar_to_tab(opts, tab_id, replacing, &viewed_tabs)?;
                if let MountProof::Unproven { cleanup } =
                    prove_sidebar_mount(opts, MuxName::Zellij, &added.pane, &build, || {
                        parse_zellij_raw(&added.pane)
                            .map_or(Ok(()), |raw_id| self.cleanup_failed_add(opts, raw_id))
                    })
                {
                    let error = MuxErr::SidebarMountUnproven {
                        pane: added.pane.to_string(),
                        view: format!("tab {tab_id}"),
                    };
                    return Err(ReconcileAddErr::unproven(error, added.pane, cleanup));
                }
                if !replacing.is_empty() {
                    replacements.push((tab_id, added.pane.clone(), replacing.to_vec()));
                    // The new pane cannot own the dock until its old neighbour
                    // closes. Account for its final geometry after execution.
                    return Ok(ReconcileAddOutcome::Verified(added.pane));
                }
                Ok(match added.dock {
                    DockOutcome::Docked => ReconcileAddOutcome::Verified(added.pane),
                    DockOutcome::Misdocked => ReconcileAddOutcome::VerifiedMisdocked(added.pane),
                })
            },
            |pane| self.close_pane(&opts.session_name, pane),
        );
        let mut post_execution_error = None;
        for (tab_id, pane, old) in replacements {
            if failure
                .as_ref()
                .is_some_and(|failure| failure.view == tab_id.to_string())
            {
                continue;
            }
            let after = match self.structural_geometry_listing(
                &opts.session_name,
                &opts.workspace_id,
                &viewed_tabs,
            ) {
                Ok(after) => after,
                Err(error) => {
                    post_execution_error = Some(error);
                    break;
                }
            };
            if after
                .panes
                .iter()
                .any(|pane| old.contains(&PaneId::from(pane.native_id())))
            {
                report.misdocked += 1;
                continue;
            }
            let Some(raw_id) = parse_zellij_raw(&pane) else {
                continue;
            };
            if let Err(error) =
                repair_sidebar_geometry(self, opts, tab_id, raw_id, &viewed_tabs, &mut report)
            {
                post_execution_error = Some(error);
                break;
            }
        }
        if detached {
            tracing::info!(
                session = %opts.session_name,
                deferred = report.deferred,
                "sidebar reconcile: no attached client; deferring in-place adds and geometry repairs",
            );
        }
        if let Some(failure) = failure {
            tracing::warn!(
                session = %opts.session_name,
                view = %failure.view,
                tags.operation = "zellij.reconcile.transaction",
                error = &failure.error as &dyn std::error::Error,
                "sidebar repair aborted; leaving remaining views unchanged",
            );
        }
        if let Some(restoration) = restoration
            && let Err(error) = restore_client_view(
                self,
                &opts.session_name,
                &opts.workspace_id,
                restoration,
                &viewed_tabs,
            )
        {
            post_execution_error.get_or_insert(error);
        }
        if let Some(error) = post_execution_error {
            report.failed += 1;
            tracing::warn!(
                session = %opts.session_name,
                tags.operation = "zellij.reconcile.post_execution",
                error = &error as &dyn std::error::Error,
                "sidebar repair encountered a post-execution read failure",
            );
        }
        Ok(report)
    }

    fn close_duplicate_sidebars(
        &self,
        session_name: &str,
        workspace_id: &WorkspaceId,
        live: &dyn SidebarLivenessSource,
    ) -> Result<SidebarRecovery> {
        let listing = self.sidebar_listing(session_name, workspace_id, live)?;
        let plan = super::super::plan_reconcile(
            &listing.views,
            &listing.live,
            ReconcileScope::CloseDuplicates,
        );
        let mut report = SidebarRecovery::default();
        if plan.is_empty() {
            return Ok(report);
        }
        // Closing the pane a client views moves its focus, which may land on
        // the surviving sidebar; return it to the tab's work pane afterwards.
        let restoration = client_restoration_target(&listing.panes, &listing.client_view);
        if let Some(failure) = execute_close_plan(plan, &mut report, |pane| {
            self.close_pane(session_name, pane)
        }) {
            tracing::warn!(
                session = %session_name,
                view = %failure.view,
                tags.operation = "zellij.reconcile.close_duplicates",
                error = &failure.error as &dyn std::error::Error,
                "duplicate sidebar close aborted; leaving remaining views unchanged",
            );
        }
        if let Some(restoration) = restoration
            && let Err(error) = restore_client_view(
                self,
                session_name,
                workspace_id,
                restoration,
                &HashSet::new(),
            )
        {
            tracing::warn!(
                session = %session_name,
                tags.operation = "zellij.reconcile.close_duplicates.restore",
                error = &error as &dyn std::error::Error,
                "could not restore the client view after closing duplicate sidebars",
            );
        }
        Ok(report)
    }

    fn open_background_view(&self, opts: &BackgroundViewOptions) -> Result<BackgroundViewLaunch> {
        let session = &opts.sidebar.session_name;
        // Idempotent on the tab name. The lead position is owned by session birth
        // ([`Self::open_sidebar`] with a `daemon`): `rimz start` births the session
        // with this tab already leading, so the common case is a no-op here. A
        // failed query propagates rather than risk a duplicate launch.
        if self.session_has_named_tab(session, &opts.view.name)? {
            return Ok(BackgroundViewLaunch::AlreadyRunning);
        }
        // Without an attached client, a late tab's layout panes never materialize.
        if !self.session_has_attached_client(session) {
            return Ok(BackgroundViewLaunch::Deferred);
        }
        let no_focus = self.supports_no_focus();
        let restore = (!no_focus)
            .then(|| self.focus_restore_target(session, Some(&opts.sidebar.workspace_id)))
            .flatten();
        // Late add: the session was born without the daemon tab (e.g. a host
        // became available after first start) and now carries one or more working
        // tabs. Zellij can't move a tab to the front, so this appended tab does
        // *not* lead — leading is a birth-time property. `--layout` gives the tab
        // its `sidebar | content | hosts…` shape directly (bypassing the tab
        // template, so the sidebar is spelled out). Zellij can drop transient
        // `new-tab` mutations under load, so keep the temp layout alive until
        // the named tab is confirmed. Each pane carries its own `cwd`, so no
        // tab-level `--cwd` is needed.
        let layout = TempLayoutFile::new(render_background_view_layout(opts)?)?;
        let mut args = vec![
            "new-tab".to_owned(),
            "--layout".to_owned(),
            layout.path().to_string_lossy().into_owned(),
            "--name".to_owned(),
            opts.view.name.clone(),
        ];
        if no_focus {
            args.push("--no-focus".to_owned());
        }
        let tab_id = self.run_new_tab_confirmed(session, &args, &opts.view.name)?;
        let runtime = self.runtime_paths_for_workspace(opts.sidebar.workspace_id.clone())?;
        self.record_new_tab(&runtime, session, tab_id, &opts.view.name)?;
        drop(layout);
        if !no_focus {
            let result = match &restore {
                Some(restore) => {
                    self.restore_attached_client_focus(session, &opts.sidebar.workspace_id, restore)
                }
                None => self.go_to_lead_tab(session),
            };
            if let Err(err) = result {
                tracing::warn!(
                    session = %session,
                    tags.operation = "zellij.focus_tab",
                    error = &err as &dyn std::error::Error,
                    "could not return focus off the freshly-added daemon tab",
                );
            }
        }
        Ok(BackgroundViewLaunch::Launched)
    }

    fn confirm_resume_tabs(
        &self,
        session: &str,
        tabs: &[ResumeTab],
    ) -> Vec<std::result::Result<(), ResumeTabUnconfirmed>> {
        if tabs.is_empty() {
            return Vec::new();
        }
        let config = crate::config::MachineConfig::load_lenient();
        let planned = tabs
            .iter()
            .map(|tab| ResumeTabShape {
                name: tab.label.clone(),
                panes: tab.pane_count(),
            })
            .collect::<Vec<_>>();
        // Zellij applies a session layout asynchronously, so a tab may list
        // before its panes do.
        let deadline = Instant::now() + super::NEW_TAB_MATERIALIZE_WINDOW;
        let mut last_observed = None;
        while let Some(remaining) = deadline_remaining(deadline) {
            let panes = match self.raw_listed_panes(session, remaining) {
                Ok(panes) => panes,
                Err(MuxErr::Timeout { .. })
                    if last_observed.is_some() && Instant::now() >= deadline =>
                {
                    break;
                }
                Err(err) => {
                    return vec![Err(ResumeTabUnconfirmed::Unlisted(err.to_string())); tabs.len()];
                }
            };
            let outcomes =
                confirm_resume_tab_shapes(&planned, &live_tab_shapes(&panes, &config.theme));
            if outcomes.iter().all(|outcome| outcome.is_ok()) {
                return outcomes;
            }
            last_observed = Some(outcomes);
            let Some(remaining) = deadline_remaining(deadline) else {
                break;
            };
            std::thread::sleep(super::NEW_TAB_MATERIALIZE_STEP.min(remaining));
        }
        last_observed.unwrap_or_else(|| vec![Err(ResumeTabUnconfirmed::Absent); tabs.len()])
    }

    fn show_view(&self, session: &str, name: &str) -> Result<crate::mux::ViewShown> {
        let clients = self.client_view(ClientFocusOptions {
            session_name: Some(session.to_owned()),
            ..Default::default()
        })?;
        if terminal_client_ids(&clients).is_empty() {
            return Ok(crate::mux::ViewShown::NoClient);
        }
        let config = crate::config::MachineConfig::load_lenient();
        let tabs = self.list_tabs(session)?;
        let Some(tab) = tabs
            .iter()
            .find(|tab| crate::theme::strip_status_glyph_suffix(&tab.name, &config.theme) == name)
        else {
            return Ok(crate::mux::ViewShown::Absent);
        };
        let position = tab.position.ok_or_else(|| {
            output_error(format!("list-tabs gave tab '{}' no position", tab.name))
        })?;
        self.go_to_tab_position(session, position)?;
        Ok(crate::mux::ViewShown::Shown)
    }

    fn open_tab(&self, opts: &TabOptions) -> Result<()> {
        // Before 0.45, new-tab always takes focus. Restore the single client
        // view afterward, or fall back to the lead tab when it cannot resolve.
        let no_focus = !opts.focus && self.supports_no_focus();
        let restore = (!opts.focus && !no_focus)
            .then(|| {
                self.focus_restore_target(
                    &opts.sidebar.session_name,
                    Some(&opts.sidebar.workspace_id),
                )
            })
            .flatten();
        let view_cols = (|| {
            let cache = self
                .topology_listing(
                    Some(&opts.sidebar.session_name),
                    None,
                    Some(&opts.sidebar.workspace_id),
                    None,
                    RECONCILE_LIST_TIMEOUT,
                )
                .ok()?;
            first_proven_view_cols(cache)
        })();
        let runtime = self.runtime_paths_for_workspace(opts.sidebar.workspace_id.clone())?;
        let width = crate::mux::SidebarWidth::from_config(
            &crate::config::MachineConfig::load_lenient().theme,
        );
        let sidebar_percent = crate::mux::width_target::resolve(&runtime, width, view_cols)
            .zellij_step(view_cols, width.max_percent)
            .0;
        let layout = TempLayoutFile::new(render_tab_layout(opts, sidebar_percent)?)?;
        let mut args = vec![
            "new-tab".to_owned(),
            "--layout".to_owned(),
            layout.path().to_string_lossy().into_owned(),
            "--name".to_owned(),
            opts.title.clone(),
        ];
        if no_focus {
            args.push("--no-focus".to_owned());
        }
        let tab_id = self.run_new_tab_confirmed(&opts.sidebar.session_name, &args, &opts.title)?;
        self.record_new_tab(&runtime, &opts.sidebar.session_name, tab_id, &opts.title)?;
        drop(layout);
        if let Some(anchor) = opts.after.as_ref()
            && let Err(err) = self.move_new_tab_after(&opts.sidebar.session_name, anchor)
        {
            tracing::warn!(
                session = %opts.sidebar.session_name,
                pane = %anchor,
                tags.operation = "zellij.move_tab",
                error = &err as &dyn std::error::Error,
                "could not place the new tab after its anchor; leaving it appended",
            );
        }
        if !opts.focus && !no_focus {
            let result = match &restore {
                Some(restore) => self.restore_attached_client_focus(
                    &opts.sidebar.session_name,
                    &opts.sidebar.workspace_id,
                    restore,
                ),
                None => self.go_to_lead_tab(&opts.sidebar.session_name),
            };
            if let Err(err) = result {
                tracing::warn!(
                    session = %opts.sidebar.session_name,
                    tags.operation = "zellij.focus_tab",
                    error = &err as &dyn std::error::Error,
                    "could not return focus after opening an unfocused tab",
                );
            }
        }
        Ok(())
    }

    fn rename_tab(
        &self,
        session: &str,
        anchor: &PaneId,
        name: &str,
        intent: TabNameIntent,
    ) -> Result<()> {
        let rename = |owners: Option<&mut BTreeMap<u64, TabOwnerRecord>>| {
            let (tab_id, current, listed) =
                self.tab_for_pane_within(session, anchor, super::super::TAB_RENAME_TIMEOUT)?;
            if let (Some(observed), Some(current)) = (intent.observed(), current.as_deref())
                && observed != current
            {
                return Ok(false);
            }
            self.zellij_action(session)
                .args([
                    "rename-tab-by-id".to_owned(),
                    tab_id.to_string(),
                    name.to_owned(),
                ])
                .run_with_timeout(super::super::TAB_RENAME_TIMEOUT)?;
            if let Some(owners) = owners {
                let live_tab_ids = listed
                    .iter()
                    .filter_map(|pane| pane.tab_id)
                    .collect::<BTreeSet<_>>();
                owners.retain(|id, _| live_tab_ids.contains(id));
                match &intent {
                    TabNameIntent::Claim { .. } => {
                        let config = crate::config::MachineConfig::load_lenient();
                        let base = crate::theme::strip_status_glyph_suffix(name, &config.theme);
                        owners.insert(
                            tab_id,
                            TabOwnerRecord {
                                base: base.to_owned(),
                                founders: vec![anchor.clone()],
                            },
                        );
                    }
                    TabNameIntent::Rebuild { base, .. } => {
                        if let Some(owner) = owners.get_mut(&tab_id) {
                            base.clone_into(&mut owner.base);
                        }
                    }
                    TabNameIntent::Release { .. } => {
                        owners.remove(&tab_id);
                    }
                    TabNameIntent::Status { .. } | TabNameIntent::Rest { .. } => {}
                }
            }
            if let TabNameIntent::Claim { pane_name } = &intent
                && let Err(err) = self
                    .zellij_action(session)
                    .args([
                        "rename-pane",
                        "--pane-id",
                        anchor.raw(),
                        "--",
                        pane_name.as_str(),
                    ])
                    .run_with_timeout(super::super::TAB_RENAME_TIMEOUT)
            {
                tracing::warn!(
                    session,
                    pane = %anchor,
                    tags.operation = "zellij.rename_pane",
                    error = &err as &dyn std::error::Error,
                    "could not pin the pane's launch name",
                );
            }
            Ok(true)
        };
        if matches!(
            intent,
            TabNameIntent::Status { .. } | TabNameIntent::Rest { .. }
        ) {
            return rename(None).map(|_| ());
        }
        let runtime = self.runtime_paths_for_session(session)?;
        tab_owner::update(&runtime, session, |owners| rename(Some(owners)))
    }

    fn close_pane(&self, session: &str, pane: &PaneId) -> Result<()> {
        ZellijBackend::close_pane(self, session, pane)
    }

    fn close_tab_of_pane(&self, session: &str, pane: &PaneId) -> Result<()> {
        let tab = self.tab_id_for_pane(session, pane)?;
        self.zellij_action(session)
            .args(["close-tab", "--tab-id", &tab.to_string()])
            .run()
            .map(|_| ())
    }

    fn close_view_floating_panes(&self, session: &str, anchor: &PaneId) -> Result<Vec<PaneId>> {
        ensure_pane_backend(anchor, MuxName::Zellij)?;
        let panes = self.topology_panes(session, None, super::super::COMMAND_TIMEOUT)?;
        let mut closed = Vec::new();
        for pane_id in floating_panes_in_anchor_view(&panes, anchor) {
            match self.close_pane(session, &pane_id) {
                Ok(()) => closed.push(pane_id),
                Err(err) => tracing::warn!(
                    session,
                    pane = %pane_id,
                    tags.operation = "zellij.close_floating_pane",
                    error = &err as &dyn std::error::Error,
                    "could not close floating pane during sidebar self-close",
                ),
            }
        }
        Ok(closed)
    }

    fn ensure_presence_plugin(&self, opts: &super::super::PresencePluginOptions) -> Result<()> {
        self.ensure_presence_plugin_for(opts)
    }

    fn version(&self) -> Result<String> {
        memoized_version(&self.version, &self.cmd().arg("--version"))
    }
}

pub(super) fn moves_to_place_after(anchor_position: u64, tab_count: u64) -> u64 {
    tab_count
        .saturating_sub(1)
        .saturating_sub(anchor_position.saturating_add(1))
}

/// One authoritative listing for the sidebar planner: the client view read
/// before it, and `live` sampled once after it.
struct SidebarListing {
    client_view: ClientView,
    panes: Vec<PaneTopologyPane>,
    live: SidebarLiveness,
    views: Vec<ViewSidebars>,
}

impl ZellijBackend {
    fn sidebar_listing(
        &self,
        session_name: &str,
        workspace_id: &WorkspaceId,
        live: &dyn SidebarLivenessSource,
    ) -> Result<SidebarListing> {
        let client_view = self
            .client_view(ClientFocusOptions {
                session_name: Some(session_name.to_owned()),
                command_timeout: Some(RECONCILE_LIST_TIMEOUT),
            })
            .unwrap_or_default();
        let panes = self
            .structural_geometry_listing(session_name, workspace_id, &HashSet::new())?
            .panes;
        let live = live.sample();
        let views = group_reconcile_panes(panes.iter().filter_map(reconcile_pane));
        Ok(SidebarListing {
            client_view,
            panes,
            live,
            views,
        })
    }
}

pub(super) fn reconcile_pane(pane: &PaneTopologyPane) -> Option<ReconcilePane> {
    if !pane.is_terminal() {
        return None;
    }
    let role = ReconcilePaneRole::from_evidence(is_sidebar_pane(pane), is_daemon_host_pane(pane));
    Some(ReconcilePane {
        view: pane.stable_tab_id?.to_string(),
        pane_id: PaneId::from(pane.native_id()),
        role,
    })
}

pub(super) fn off_spec_sidebars(
    panes: &[PaneTopologyPane],
    closing: &[PaneId],
    width_target: Option<crate::mux::SidebarTarget>,
    max_percent: u16,
) -> Vec<(u64, u64)> {
    let closing: HashSet<u64> = closing.iter().filter_map(parse_zellij_raw).collect();
    panes
        .iter()
        .filter(|pane| pane.is_live_terminal() && is_sidebar_pane(pane))
        .filter(|pane| !closing.contains(&pane.id))
        .filter(|pane| !tab_fullscreen_active(panes, pane.tab_position))
        .filter(|pane| sidebar_geometry_off_spec(pane, panes, &closing, width_target, max_percent))
        .filter_map(|pane| Some((pane.stable_tab_id?, pane.id)))
        .collect()
}

fn parse_zellij_raw(pane: &PaneId) -> Option<u64> {
    ZellijPaneId::try_from(pane)
        .ok()
        .and_then(ZellijPaneId::terminal_id)
}

fn repair_sidebar_geometry(
    backend: &ZellijBackend,
    opts: &SidebarPaneOptions,
    tab_id: u64,
    raw_id: u64,
    viewed_tabs: &HashSet<u64>,
    report: &mut SidebarRecovery,
) -> Result<()> {
    let changed = backend.converge_sidebar_geometry(opts, tab_id, raw_id, viewed_tabs)?;
    match backend.sidebar_dock_outcome(
        &opts.session_name,
        &opts.workspace_id,
        tab_id,
        raw_id,
        viewed_tabs,
    )? {
        DockOutcome::Docked => {
            if changed {
                report.redocked += 1;
            }
        }
        DockOutcome::Misdocked => {
            report.misdocked += 1;
        }
    }
    Ok(())
}

fn client_restoration_target(
    panes: &[PaneTopologyPane],
    view: &ClientView,
) -> Option<(u64, Option<u64>)> {
    let mut viewed = view
        .viewed_panes
        .iter()
        .filter_map(parse_zellij_raw)
        .collect::<Vec<_>>();
    viewed.sort_unstable();
    viewed.dedup();
    let [viewed] = viewed.as_slice() else {
        return None;
    };
    let pane = panes
        .iter()
        .find(|pane| pane.id == *viewed && pane.is_live_terminal())?;
    Some((
        pane.stable_tab_id?,
        (!is_sidebar_pane(pane)).then_some(pane.id),
    ))
}

fn restore_client_view(
    backend: &ZellijBackend,
    session_name: &str,
    workspace_id: &WorkspaceId,
    restoration: (u64, Option<u64>),
    viewed_tabs: &HashSet<u64>,
) -> Result<()> {
    let panes = backend
        .structural_geometry_listing(session_name, workspace_id, viewed_tabs)?
        .panes;
    let (tab_id, preferred) = restoration;
    let Some(tab_position) = panes
        .iter()
        .find(|pane| pane.stable_tab_id == Some(tab_id))
        .map(|pane| pane.tab_position)
    else {
        return Ok(());
    };
    let work = preferred
        .filter(|id| {
            panes.iter().any(|pane| {
                pane.id == *id
                    && pane.stable_tab_id == Some(tab_id)
                    && pane.is_live_terminal()
                    && !is_sidebar_pane(pane)
            })
        })
        .or_else(|| super::raw_pane::leftmost_live_work_pane(&panes, tab_position));
    let Some(work) = work else {
        return Ok(());
    };
    let Ok(runtime) = backend.runtime_paths_for_workspace(workspace_id.clone()) else {
        return Ok(());
    };
    let pane = PaneId::from(ZellijPaneId::Terminal(work));
    let _ = execute_focus_restoration(
        backend,
        &runtime,
        session_name,
        &pane,
        Some(tab_position),
        crate::mux::focus_anchor::FocusDispatchRetries {
            attempts: super::FOCUS_RESTORE_ATTEMPTS,
            delay: super::FOCUS_RESTORE_RETRY_DELAY,
        },
    );
    Ok(())
}

pub(super) fn execute_focus_restoration(
    backend: &ZellijBackend,
    runtime: &crate::disk::paths::RuntimePaths,
    session_name: &str,
    pane: &PaneId,
    tab_position: Option<u64>,
    retries: crate::mux::focus_anchor::FocusDispatchRetries,
) -> std::result::Result<(), crate::mux::focus_anchor::FocusActionError> {
    let nonce = crate::mux::focus_anchor::request_action(
        backend,
        runtime,
        session_name,
        crate::mux::focus_anchor::FocusActionRequest {
            pane_id: pane.clone(),
            origin: crate::mux::focus_anchor::FocusOrigin::User,
            input_at_ms: None,
            repair_generation: None,
            expected_pre_action: None,
            placement: None,
            order: None,
        },
    )?;
    if let Some(tab_position) = tab_position {
        let _ = backend.go_to_tab_position(session_name, tab_position);
    }
    if crate::mux::focus_anchor::dispatch_action(
        backend,
        runtime,
        session_name,
        pane,
        nonce,
        retries,
    )? {
        Ok(())
    } else {
        Err(crate::mux::focus_anchor::FocusActionError::Superseded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_listing_preserves_tab_viewed_by_native_identity() {
        let cache = |panes| {
            serde_json::from_value(serde_json::json!({
                "session_name": "room", "produced_at_ms": 42, "panes": panes
            }))
            .unwrap()
        };
        let mut listed = cache(serde_json::json!([
            {"id": 1, "tab_position": 0},
            {"id": 2, "tab_position": 0, "tab_viewed": true},
            {"id": 3, "tab_position": 0},
            {"id": 1, "is_plugin": true, "tab_position": 0}
        ]));
        let prior = cache(serde_json::json!([
            {"id": 1, "tab_position": 0, "tab_viewed": true},
            {"id": 2, "tab_position": 0, "tab_viewed": false}
        ]));
        merge_topology_enrichment(&mut listed, prior);
        let encoded = serde_json::to_value(listed).unwrap();
        assert_eq!(encoded["panes"][0]["tab_viewed"], true);
        assert_eq!(encoded["panes"][1]["tab_viewed"], true);
        assert!(encoded["panes"][2].get("tab_viewed").is_none());
        assert!(encoded["panes"][3].get("tab_viewed").is_none());
    }
}
