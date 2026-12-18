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
    first_proven_view_cols, floating_panes_in_anchor_view, is_sidebar_pane,
    sidebar_geometry_off_spec, tab_fullscreen_active,
};
use super::sidebar::DockOutcome;
use super::tab_owner;
use super::{
    HEALTH_PROBE_RETRY_DELAY, RECONCILE_LIST_TIMEOUT, ZellijBackend, env_prefixed, output_error,
};
use crate::disk::paths::RuntimePaths;
use crate::ids::{MuxName, PaneId, WorkspaceId};
use crate::mux::PaneRect;
use crate::mux::popup::{PALETTE_POPUP_TITLE, PopupArea, PopupSize};
use crate::mux::tab_name::{TabNameIntent, TabOwnerRecord};
use crate::mux::{
    BackgroundViewLaunch, BackgroundViewOptions, CachedPaneRoster, ClientFocusOptions, ClientView,
    CommandSpec, CompanionAppendErr, CompanionPaneAppend, DaemonView, MuxBackend, MuxErr,
    PaneCapture, PaneListOptions, PaneListing, PopupOutcome, ReconcileAddErr, ReconcileAddOutcome,
    ReconcilePane, ReconcileScope, Result, ResumeTab, ResumeTabShape, ResumeTabUnconfirmed,
    SessionHealth, SessionLiveness, SidebarLiveness, SidebarLivenessSource, SidebarPaneOptions,
    SidebarRecovery, SplitDirection, SplitPaneOptions, SplitPlacement, SplitTarget, TabOptions,
    ViewSidebars, confirm_resume_tab_shapes, ensure_pane_backend, execute_close_plan,
    execute_reconcile_plan, group_reconcile_panes, memoized_version,
};
use crate::pane::keys::{BRACKET_PASTE_CLOSE, BRACKET_PASTE_OPEN, NamedKey, paste_payload};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub(super) struct RawTab {
    pub(super) name: String,
    pub(super) tab_id: u64,
    #[serde(default)]
    pub(super) position: Option<u64>,
    #[serde(default)]
    selectable_tiled_panes_count: u64,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    viewport_columns: u16,
    #[serde(default)]
    viewport_rows: u16,
    #[serde(default)]
    are_floating_panes_visible: bool,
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
    #[serde(default)]
    tab_id: Option<u64>,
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
    prior: &BTreeMap<u64, TabOwnerRecord>,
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
    tabs.retain(|id, record| live_tab_ids.contains(id) || prior.get(id) != Some(record));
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

pub(super) fn deadline_remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
}

fn split_direction(direction: SplitDirection) -> &'static str {
    match direction {
        SplitDirection::Left | SplitDirection::Right => "right",
        SplitDirection::Down => "down",
    }
}

fn zellij_action_target(pane: &PaneId) -> Result<String> {
    ensure_pane_backend(pane, MuxName::Zellij)?;
    Ok(ZellijPaneId::try_from(pane)
        .map_err(output_error)?
        .action_target())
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

    fn parsed_version(&self) -> Option<(u32, u32, u32)> {
        self.version()
            .ok()
            .as_deref()
            .and_then(super::parse_version)
    }

    fn version_at_least(&self, floor: (u32, u32, u32)) -> bool {
        self.parsed_version()
            .is_some_and(|version| version >= floor)
    }

    pub(super) fn supports_no_focus(&self) -> bool {
        self.version_at_least(super::MIN_NO_FOCUS_ZELLIJ_VERSION)
    }

    pub(super) fn supports_session_ids(&self) -> bool {
        self.version_at_least(super::MIN_SESSION_ID_ZELLIJ_VERSION)
    }

    pub(super) fn uses_bars_link_plugin(&self) -> bool {
        self.version_at_least(super::MIN_BARS_LINK_PLUGIN_ZELLIJ_VERSION)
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
        self.version_at_least(super::MIN_DETACHED_TAB_ZERO_FOCUS_ZELLIJ_VERSION)
    }

    pub(super) fn unloads_plugins_without_clients(&self) -> bool {
        self.version_at_least(super::MIN_CLIENT_SCOPED_PLUGINS_ZELLIJ_VERSION)
    }

    pub(super) fn session_has_no_attached_clients(&self, session: &str, timeout: Duration) -> bool {
        self.client_view(ClientFocusOptions {
            session_name: Some(session.to_owned()),
            command_timeout: Some(timeout),
        })
        .is_ok_and(|view| view.presence.human_clients == 0)
    }

    fn companion_append_target(
        &self,
        session: &str,
        anchor: &PaneId,
        timeout: Duration,
    ) -> Result<Option<PaneId>> {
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
        let mut work = Vec::new();
        for pane in listed.into_iter().filter(|pane| pane.tab_id == Some(tab)) {
            if pane.is_fullscreen || pane.is_suppressed {
                return Ok(None);
            }
            if pane.is_plugin
                || pane.is_floating
                || pane.title.as_deref() == Some(crate::pane::SIDEBAR_CHROME_TITLE)
            {
                continue;
            }
            let (Some(x), Some(y), Some(cols), Some(rows)) =
                (pane.pane_x, pane.pane_y, pane.pane_columns, pane.pane_rows)
            else {
                return Ok(None);
            };
            if cols == 0
                || rows == 0
                || x.checked_add(cols).is_none()
                || y.checked_add(rows).is_none()
            {
                return Ok(None);
            }
            let content_rows = pane
                .pane_content_rows
                .map(u64::from)
                .unwrap_or_else(|| rows.saturating_sub(2));
            let rect = PaneRect {
                pane_id: PaneId::from(ZellijPaneId::Terminal(pane.id)),
                x,
                y,
                cols,
                rows,
            };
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

    fn tab_id_for_pane(&self, session_name: &str, pane: &PaneId) -> Result<u64> {
        self.tab_for_pane_within(session_name, pane, super::super::COMMAND_TIMEOUT)
            .map(|(tab_id, _, _)| tab_id)
    }

    fn tab_for_pane_within(
        &self,
        session_name: &str,
        pane: &PaneId,
        timeout: Duration,
    ) -> Result<(u64, Option<String>, Vec<RawListedPane>)> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let pane_id = ZellijPaneId::terminal_id_of(pane).ok_or_else(|| {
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
            .ok_or_else(|| output_error(format!("target pane `{pane}` is absent")))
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
        let budget = self.health_probe_timeout();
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
            Some(workspace_id) => {
                self.topology_listing(
                    session_name,
                    Some(workspace_id),
                    Some(crate::utils::time::unix_now_ms()),
                    super::super::COMMAND_TIMEOUT,
                )
                .ok()?
                .panes
            }
            None => self
                .raw_listed_panes(session_name, super::super::COMMAND_TIMEOUT)
                .ok()?
                .into_iter()
                .map(PaneTopologyPane::from)
                .collect(),
        };
        panes.iter().find_map(|candidate| {
            (candidate.is_live_terminal()
                && ZellijPaneId::terminal_id_of(pane) == Some(candidate.id))
            .then_some(pane.clone())
        })
    }

    fn restore_attached_client_focus(
        &self,
        session_name: &str,
        workspace_id: &WorkspaceId,
        restore: &PaneId,
    ) -> Result<()> {
        let pane_id = ZellijPaneId::terminal_id_of(restore).ok_or_else(|| {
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

    fn return_focus(
        &self,
        session: &str,
        workspace_id: &WorkspaceId,
        restore: Option<&PaneId>,
    ) -> Result<()> {
        match restore {
            Some(restore) => self.restore_attached_client_focus(session, workspace_id, restore),
            None => self.go_to_lead_tab(session),
        }
    }

    fn move_new_tab_after(&self, session: &str, anchor: &PaneId, new_tab_id: u64) -> Result<()> {
        ensure_pane_backend(anchor, MuxName::Zellij)?;
        let panes: Vec<PaneTopologyPane> = self
            .raw_listed_panes(session, RECONCILE_LIST_TIMEOUT)?
            .into_iter()
            .map(Into::into)
            .collect();
        let anchor_id = ZellijPaneId::terminal_id_of(anchor)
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
        let new_tab_position = panes
            .iter()
            .find(|pane| pane.stable_tab_id == Some(new_tab_id) && pane.is_live_terminal())
            .map(|pane| pane.tab_position)
            .ok_or_else(|| {
                output_error(format!(
                    "new tab {new_tab_id} has no live terminal pane in session `{session}`"
                ))
            })?;
        let move_count = moves_to_place_after(anchor_position, new_tab_position);
        for completed in 0..move_count {
            self.zellij_action(session)
                .args(["move-tab", "left", "--tab-id", &new_tab_id.to_string()])
                .run()?;
            let expected_position = new_tab_position - completed - 1;
            let moved = confirm_tab_action(|| {
                Ok(self
                    .raw_listed_panes(session, RECONCILE_LIST_TIMEOUT)?
                    .into_iter()
                    .map(PaneTopologyPane::from)
                    .any(|pane| {
                        pane.stable_tab_id == Some(new_tab_id)
                            && pane.is_live_terminal()
                            && pane.tab_position == expected_position
                    }))
            })?;
            if !moved {
                return Err(output_error(
                    "new tab did not move to the requested position",
                ));
            }
        }
        Ok(())
    }

    fn new_layout_tab(
        &self,
        session: &str,
        name: &str,
        layout: &TempLayoutFile,
        no_focus: bool,
    ) -> Result<u64> {
        let mut args = vec![
            "new-tab".to_owned(),
            "--layout".to_owned(),
            layout.path().to_string_lossy().into_owned(),
            "--name".to_owned(),
            name.to_owned(),
        ];
        if no_focus {
            args.push("--no-focus".to_owned());
        }
        self.run_new_tab_confirmed(session, &args, name)
    }

    fn run_new_tab_confirmed(&self, session: &str, args: &[String], tab_name: &str) -> Result<u64> {
        let tabs = self.list_tabs(session)?;
        let config = crate::config::MachineConfig::load_lenient();
        let theme = &config.theme;
        let named =
            |tab: &RawTab| crate::theme::strip_status_glyph_suffix(&tab.name, theme) == tab_name;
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
        let prior = tab_owner::read(runtime, session);
        let listed = match self.raw_listed_panes(session, super::super::COMMAND_TIMEOUT) {
            Ok(listed) if !listed.is_empty() => Some(listed),
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(session, tab_id, error = %err, "could not resolve tab founders");
                None
            }
        };
        tab_owner::update(runtime, session, |tabs| {
            if let Some(listed) = &listed {
                record_tab_birth(tabs, &prior, tab_id, base, listed);
                return Ok(true);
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
        background_views: &[DaemonView],
    ) -> Result<()> {
        let _ = self.confirm_resume_tabs(&opts.session_name, &opts.resume_tabs);
        let labels = opts
            .resume_tabs
            .iter()
            .map(|tab| tab.label.as_str())
            .chain(background_views.iter().map(|view| view.name.as_str()))
            .collect::<BTreeSet<_>>();
        if labels.is_empty() {
            return Ok(());
        }
        let runtime = self.runtime_paths_for_workspace(opts.workspace_id.clone())?;
        let config = crate::config::MachineConfig::load_lenient();
        let prior = tab_owner::read(&runtime, &opts.session_name);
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
            return Ok(());
        }
        tab_owner::update(&runtime, &opts.session_name, |owners| {
            for (id, base) in &tabs {
                record_tab_birth(owners, &prior, *id, base, &panes);
            }
            Ok(true)
        })
    }

    fn close_unconfirmed_tab(&self, session: &str, tab: u64) {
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
        self.list_tabs_within(session, super::super::COMMAND_TIMEOUT)
    }

    fn list_tabs_within(&self, session: &str, timeout: Duration) -> Result<Vec<RawTab>> {
        let spec = self
            .zellij_action(session)
            .args(["list-tabs", "--json", "--panes"]);
        self.retry_action_reply(
            session,
            spec,
            timeout,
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

    fn focus_pane_from_within(
        &self,
        pane: &PaneId,
        source: &PaneId,
        session: &str,
        runtime: &RuntimePaths,
        timeout: Duration,
    ) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        ensure_pane_backend(source, MuxName::Zellij)?;
        let target = zellij_action_target(pane)?;
        let source = zellij_action_target(source)?;
        self.focus_pane_via_presence_pipe_within(session, runtime, &target, &source, timeout)
    }

    fn find_live_palette_pane(
        &self,
        session_name: &str,
        deadline: Instant,
        budget: Duration,
    ) -> Result<Option<PaneId>> {
        for _ in 0..2 {
            let remaining = remaining_budget(deadline, budget, || {
                (
                    self.cmd().program,
                    format!("--session {session_name} action list-panes --all --json"),
                )
            })?;
            if let Some(pane_id) = self
                .raw_listed_panes(session_name, remaining)?
                .into_iter()
                .map(PaneTopologyPane::from)
                .find(|pane| {
                    pane.is_listed_pane()
                        && pane.is_floating
                        && pane.title.as_deref() == Some(PALETTE_POPUP_TITLE)
                })
                .map(|pane| PaneId::from(pane.native_id()))
            {
                return Ok(Some(pane_id));
            }
        }
        Ok(None)
    }

    fn confirm_palette_focused(
        &self,
        session_name: &str,
        palette: &PaneId,
        source: &PaneId,
        deadline: Instant,
        budget: Duration,
    ) -> Result<bool> {
        let spec = self.zellij_action(session_name).arg("list-clients");
        let remaining = remaining_budget(deadline, budget, || {
            (spec.program.clone(), spec.args.join(" "))
        })?;
        let view = self.retry_action_reply(
            session_name,
            spec,
            remaining,
            false,
            "`list-clients` returned no header on every attempt",
            |stdout| parse_client_view(stdout, |_| None).map(Ok),
        )?;
        Ok(view.clients.iter().any(|client| &client.pane_id == palette)
            && (source == palette || !view.clients.iter().any(|client| &client.pane_id == source)))
    }

    fn reveal_palette_pane(&self, request: &crate::mux::PopupRequest) -> Result<Option<PaneId>> {
        let budget = self.popup_reveal_timeout();
        let deadline = Instant::now() + budget;
        let Some(pane_id) = self.find_live_palette_pane(&request.session_name, deadline, budget)?
        else {
            return Ok(None);
        };
        if let (Some(source), Some(runtime)) =
            (request.anchor_pane.as_ref(), request.runtime_paths.as_ref())
        {
            let remaining = remaining_budget(deadline, budget, || {
                (
                    self.cmd().program,
                    format!(
                        "--session {} pipe --name {}",
                        request.session_name,
                        super::PRESENCE_FOCUS_PANE_PIPE
                    ),
                )
            })?;
            match self.focus_pane_from_within(
                &pane_id,
                source,
                &request.session_name,
                runtime,
                remaining.min(super::PRESENCE_PIPE_TIMEOUT),
            ) {
                Ok(()) => {
                    if self.confirm_palette_focused(
                        &request.session_name,
                        &pane_id,
                        source,
                        deadline,
                        budget,
                    )? {
                        return Ok(Some(pane_id));
                    }
                }
                Err(MuxErr::PresenceBuildSkew { .. }) => {}
                Err(err) => return Err(err),
            }
        }
        let target = zellij_action_target(&pane_id)?;
        let focus_spec = self
            .zellij_action(&request.session_name)
            .args(["focus-pane-id", &target]);
        let remaining = remaining_budget(deadline, budget, || {
            (focus_spec.program.clone(), focus_spec.args.join(" "))
        })?;
        let focus_output = focus_spec.output_raw_with_timeout(remaining)?;
        if focus_pane_revealed(&focus_spec, &request.session_name, &focus_output)? {
            Ok(Some(pane_id))
        } else {
            Ok(None)
        }
    }
}

fn remaining_budget(
    deadline: Instant,
    budget: Duration,
    command: impl FnOnce() -> (String, String),
) -> Result<Duration> {
    deadline_remaining(deadline).ok_or_else(|| {
        let (program, args) = command();
        MuxErr::Timeout {
            program,
            args,
            timeout: budget,
        }
    })
}

fn focus_pane_revealed(
    spec: &CommandSpec,
    session_name: &str,
    output: &std::process::Output,
) -> Result<bool> {
    if is_session_not_found(&output.stderr) || is_session_not_found(&output.stdout) {
        return Err(MuxErr::SessionNotFound {
            session: session_name.to_owned(),
        });
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lower = stderr.to_ascii_lowercase();
    match output.status.code() {
        Some(0) => Ok(true),
        Some(2) if lower.contains("already focused") => Ok(true),
        Some(2)
            if (lower.contains("pane") || lower.contains("tab")) && lower.contains("not found") =>
        {
            Ok(false)
        }
        _ => Err(spec.command_error(stderr.into_owned())),
    }
}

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
    fn open_popup(&self, request: &crate::mux::PopupRequest) -> Result<PopupOutcome> {
        let already_open = self
            .list_panes(PaneListOptions {
                session_name: Some(request.session_name.clone()),
                runtime_paths: request.runtime_paths.clone(),
                workspace_id: request
                    .runtime_paths
                    .as_ref()
                    .map(|rt| rt.workspace_id.clone()),
                ..Default::default()
            })
            .is_ok_and(|listing| {
                listing.panes.iter().any(|pane| {
                    pane.is_floating && pane.title.as_deref() == Some(PALETTE_POPUP_TITLE)
                })
            });
        if already_open && let Some(revealed) = self.reveal_palette_pane(request)? {
            return Ok(PopupOutcome::Revealed(revealed));
        }
        let area = self.popup_area(&request.session_name);
        let [width, height] = PopupSize::resolve(&request.size, area).words();
        self.zellij_action(&request.session_name)
            .args([
                "new-pane",
                "--floating",
                "--close-on-exit",
                "--name",
                PALETTE_POPUP_TITLE,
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
            .map(|_| PopupOutcome::Opened)
    }

    fn pane_content_size(
        &self,
        pane: &PaneId,
        session: Option<&str>,
        timeout: Duration,
    ) -> Result<Option<crate::mux::PaneContentSize>> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let id = ZellijPaneId::terminal_id_of(pane)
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

    fn attach_command(&self, name: &str, config: &crate::config::MultiplexerConfig) -> CommandSpec {
        self.cmd()
            .without_mux_context()
            .args(["attach".to_owned(), name.to_owned(), "options".to_owned()])
            .args(super::zellij_client_options_args(&config.zellij))
    }

    fn attach_may_drop_early(&self) -> bool {
        self.parsed_version()
            .is_some_and(|version| version < (0, 46, 0))
    }

    fn attach_existing_command(&self, name: &str) -> CommandSpec {
        self.existing_attach_with_style(
            name,
            crate::config::MachineConfig::load_lenient().room.style,
        )
    }

    fn attach_readonly_command(&self, name: &str) -> CommandSpec {
        self.attach_existing_command(name)
    }

    fn detach(&self, _name: &str) -> Result<()> {
        let session = self.resolve_session(None)?;
        self.zellij_action(&session).arg("detach").run().map(|_| ())
    }

    fn kill_session(&self, name: &str) -> Result<()> {
        self.delete_session(name)
    }

    fn list_sessions_within(&self, timeout: std::time::Duration) -> Result<Vec<String>> {
        let spec = self.cmd().arg("list-sessions");
        let listing = super::session::session_listing(&spec, timeout)?;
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
        let (cache, authoritative, live_clients) = self.read_topology(
            (!session_name.is_empty()).then_some(session_name.as_str()),
            opts.runtime_paths.as_ref(),
            opts.workspace_id.as_ref(),
            opts.min_topology_produced_at_ms,
            opts.consistency,
            timeout,
        )?;
        let runtime = opts
            .runtime_paths
            .or_else(|| {
                opts.workspace_id
                    .and_then(|id| self.runtime_paths_for_workspace(id).ok())
            })
            .or_else(|| self.runtime_paths_for_session(&cache.session_name).ok());
        Ok(cache.into_pane_listing_with_views(
            session_name,
            authoritative,
            runtime.as_ref(),
            live_clients,
        ))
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
        let session = self.resolve_session(target.session_name())?;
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
        let target = zellij_action_target(pane)?;
        let session = self.resolve_session(session)?;
        let spec = self.zellij_action(&session).arg("focus-pane-id");
        spec.arg(target).run().map(|_| ())
    }

    fn focus_pane_from(
        &self,
        pane: &PaneId,
        source: &PaneId,
        session: &str,
        runtime: &crate::disk::paths::RuntimePaths,
    ) -> Result<()> {
        self.focus_pane_from_within(pane, source, session, runtime, super::PRESENCE_PIPE_TIMEOUT)
    }

    fn toggle_fullscreen(&self, pane: &PaneId, session: Option<&str>) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Zellij)?;
        let session =
            session.ok_or_else(|| output_error("fullscreen toggle requires a session name"))?;
        let target = zellij_action_target(pane)?;
        self.zellij_action(session)
            .args(["toggle-fullscreen", "--pane-id", &target])
            .run()
            .map(|_| ())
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
        let target = zellij_action_target(pane)?;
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
        let target = zellij_action_target(pane)?;
        let mut spec = self.zellij_action(session).arg("dump-screen");
        if ansi {
            spec = spec.arg("-a");
        }
        if lines.is_some() {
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
        let target = zellij_action_target(pane)?;
        self.zellij_action(session)
            .args(["write-chars", "--pane-id", &target, "--", text])
            .run()
            .map(|_| ())
    }

    fn send_key(&self, pane: &PaneId, session: &str, key: NamedKey) -> Result<()> {
        let target = zellij_action_target(pane)?;
        let bytes = key.write_bytes().iter().map(u8::to_string);
        self.zellij_action(session)
            .args(["write", "--pane-id", &target])
            .args(bytes)
            .run()
            .map(|_| ())
    }

    fn paste_text(&self, pane: &PaneId, session: &str, text: &str) -> Result<()> {
        let target = zellij_action_target(pane)?;
        let payload = paste_payload(text);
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

    fn open_sidebar(
        &self,
        opts: &SidebarPaneOptions,
        background_views: &[DaemonView],
    ) -> Result<()> {
        match self.session_state(&opts.session_name) {
            SessionLiveness::Absent => self.create_session_with_sidebar(opts, background_views),
            SessionLiveness::Exited => {
                self.delete_session(&opts.session_name)?;
                self.create_session_with_sidebar(opts, background_views)
            }
            SessionLiveness::Live => {
                match self
                    .topology_listing(
                        &opts.session_name,
                        Some(&opts.workspace_id),
                        None,
                        self.health_probe_timeout(),
                    )
                    .map(drop)
                {
                    Ok(()) => {
                        self.delete_session(&opts.session_name)?;
                        self.create_session_with_sidebar(opts, background_views)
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
            SessionLiveness::Absent => SessionHealth::Healthy,
            SessionLiveness::Exited => SessionHealth::Stuck,
            SessionLiveness::Live => self.live_session_health(name),
        })
    }

    fn ensure_clean_session(
        &self,
        opts: &SidebarPaneOptions,
        background_views: &[DaemonView],
    ) -> Result<SessionHealth> {
        let state = self.session_state(&opts.session_name);
        if matches!(state, SessionLiveness::Live) {
            return Ok(self.live_session_health(&opts.session_name));
        }
        let rebirth = || -> Result<()> {
            if !matches!(state, SessionLiveness::Absent) {
                self.delete_session(&opts.session_name)?;
            }
            self.create_session_with_sidebar(opts, background_views)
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
        let off_spec = if scope == ReconcileScope::MountMissing {
            Vec::new()
        } else {
            off_spec_sidebars(&panes, &planned_closes, Some(opts.target), opts.max_percent)
        };
        if plan.is_empty() && off_spec.is_empty() {
            return Ok(SidebarRecovery::default());
        }

        let mut report = SidebarRecovery::default();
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
                        ZellijPaneId::terminal_id_of(&added.pane)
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
            let Some(raw_id) = ZellijPaneId::terminal_id_of(&pane) else {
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
        if self.session_has_named_tab(session, &opts.view.name)? {
            return Ok(BackgroundViewLaunch::AlreadyRunning);
        }
        if !self.session_has_attached_client(session) {
            return Ok(BackgroundViewLaunch::Deferred);
        }
        let no_focus = self.supports_no_focus();
        let restore = (!no_focus)
            .then(|| self.focus_restore_target(session, Some(&opts.sidebar.workspace_id)))
            .flatten();
        let layout = TempLayoutFile::new(render_background_view_layout(opts)?)?;
        let tab_id = self.new_layout_tab(session, &opts.view.name, &layout, no_focus)?;
        let runtime = self.runtime_paths_for_workspace(opts.sidebar.workspace_id.clone())?;
        self.record_new_tab(&runtime, session, tab_id, &opts.view.name)?;
        drop(layout);
        if !no_focus
            && let Err(err) =
                self.return_focus(session, &opts.sidebar.workspace_id, restore.as_ref())
        {
            tracing::warn!(
                session = %session,
                view = %opts.view.name,
                tags.operation = "zellij.focus_tab",
                error = &err as &dyn std::error::Error,
                "could not return focus off the freshly-added background view",
            );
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
                    &opts.sidebar.session_name,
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
        let tab_id =
            self.new_layout_tab(&opts.sidebar.session_name, &opts.title, &layout, no_focus)?;
        self.record_new_tab(&runtime, &opts.sidebar.session_name, tab_id, &opts.title)?;
        drop(layout);
        if let Some(anchor) = opts.after.as_ref()
            && let Err(err) = self.move_new_tab_after(&opts.sidebar.session_name, anchor, tab_id)
        {
            tracing::warn!(
                session = %opts.sidebar.session_name,
                pane = %anchor,
                tags.operation = "zellij.move_tab",
                error = &err as &dyn std::error::Error,
                "could not place the new tab after its anchor; leaving it appended",
            );
        }
        if !opts.focus
            && !no_focus
            && let Err(err) = self.return_focus(
                &opts.sidebar.session_name,
                &opts.sidebar.workspace_id,
                restore.as_ref(),
            )
        {
            tracing::warn!(
                session = %opts.sidebar.session_name,
                tags.operation = "zellij.focus_tab",
                error = &err as &dyn std::error::Error,
                "could not return focus after opening an unfocused tab",
            );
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
        ensure_pane_backend(anchor, MuxName::Zellij)?;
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
        let target = zellij_action_target(pane)?;
        self.zellij_action(session)
            .args(["close-pane".to_owned(), "--pane-id".to_owned(), target])
            .run()
            .map(|_| ())
    }

    fn close_tab_of_pane(&self, session: &str, pane: &PaneId) -> Result<()> {
        let tab = self.tab_id_for_pane(session, pane)?;
        self.zellij_action(session)
            .args(["close-tab", "--tab-id", &tab.to_string()])
            .run()
            .map(|_| ())
    }

    fn clear_way_for_split(&self, session: &str, pane: &PaneId) -> Result<()> {
        let budget = super::super::COMMAND_TIMEOUT;
        let deadline = Instant::now() + budget;
        let (tab_id, _, listed) = self.tab_for_pane_within(session, pane, budget)?;
        if listed.iter().any(|candidate| {
            !candidate.is_plugin
                && candidate.is_floating
                && ZellijPaneId::terminal_id_of(pane) == Some(candidate.id)
        }) {
            return Err(output_error(format!("target pane `{pane}` is floating")));
        }
        let tab = tab_id.to_string();
        let hide = self
            .zellij_action(session)
            .args(["hide-floating-panes", "--tab-id", &tab]);
        let remaining = remaining_budget(deadline, budget, || {
            (hide.program.clone(), hide.args.join(" "))
        })?;
        let output = hide.output_raw_with_timeout(remaining)?;
        if is_session_not_found(&output.stderr) {
            return Err(MuxErr::SessionNotFound {
                session: session.to_owned(),
            });
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        match output.status.code() {
            Some(0) => {}
            Some(2) if stderr.trim().is_empty() => {}
            _ => return Err(hide.command_error(stderr.into_owned())),
        }
        let remaining = remaining_budget(deadline, budget, || {
            (
                self.cmd().program,
                format!("--session {session} action list-tabs --json --panes"),
            )
        })?;
        match self
            .list_tabs_within(session, remaining)?
            .iter()
            .find(|listed| listed.tab_id == tab_id)
        {
            Some(listed) if !listed.are_floating_panes_visible => Ok(()),
            Some(_) => Err(output_error(format!(
                "floating panes on tab {tab_id} stayed visible after hiding them"
            ))),
            None => Err(output_error(format!(
                "tab {tab_id} is absent from session `{session}`"
            ))),
        }
    }

    fn reveal_pane(&self, session: &str, pane: &PaneId) -> Result<()> {
        let target = zellij_action_target(pane)?;
        let spec = self.zellij_action(session).args(["focus-pane-id", &target]);
        let output = spec.output_raw_with_timeout(super::super::COMMAND_TIMEOUT)?;
        if focus_pane_revealed(&spec, session, &output)? {
            return Ok(());
        }
        Err(spec.command_error(String::from_utf8_lossy(&output.stderr).into_owned()))
    }

    fn close_view_floating_panes(&self, session: &str, anchor: &PaneId) -> Result<Vec<PaneId>> {
        ensure_pane_backend(anchor, MuxName::Zellij)?;
        let panes = self
            .topology_listing(session, None, None, super::super::COMMAND_TIMEOUT)?
            .panes;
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

pub(super) fn moves_to_place_after(anchor_position: u64, tab_position: u64) -> u64 {
    tab_position.saturating_sub(anchor_position.saturating_add(1))
}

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
    Some(ReconcilePane {
        view: pane.stable_tab_id?.to_string(),
        pane_id: PaneId::from(pane.native_id()),
        is_sidebar: is_sidebar_pane(pane),
    })
}

pub(super) fn off_spec_sidebars(
    panes: &[PaneTopologyPane],
    closing: &[PaneId],
    width_target: Option<crate::mux::SidebarTarget>,
    max_percent: u16,
) -> Vec<(u64, u64)> {
    let closing: HashSet<u64> = closing
        .iter()
        .filter_map(ZellijPaneId::terminal_id_of)
        .collect();
    panes
        .iter()
        .filter(|pane| pane.is_live_terminal() && is_sidebar_pane(pane))
        .filter(|pane| !closing.contains(&pane.id))
        .filter(|pane| !tab_fullscreen_active(panes, pane.tab_position))
        .filter(|pane| sidebar_geometry_off_spec(pane, panes, &closing, width_target, max_percent))
        .filter_map(|pane| Some((pane.stable_tab_id?, pane.id)))
        .collect()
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
        .filter_map(ZellijPaneId::terminal_id_of)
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
    crate::mux::focus_anchor::execute_action_with(
        backend,
        runtime,
        session_name,
        pane,
        retries,
        || {
            if let Some(tab_position) = tab_position {
                let _ = backend.go_to_tab_position(session_name, tab_position);
            }
        },
    )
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
