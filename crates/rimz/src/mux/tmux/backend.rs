use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use super::super::mount_proof::{MountProof, prove_sidebar_mount, sidebar_build_identity};
use super::layout::{Layout, Refusal};
use super::options::{
    after_new_window_hook_set_cmd, birth_shell_cleanup_hook_set_cmd, birth_split_commands,
    sidebar_width_option_seed_cmd, sidebar_width_option_set_cmd, spawn_command_is_sidebar_serve,
    stack_hook_commands,
};
use super::parse::{parse_client_view, parse_floating_pane_ids, parse_pane_line};
use super::window::{SplitAxis, TmuxPaneGeometry};
use super::{TmuxBackend, format_literal, output_error};
use crate::ids::{MuxName, PaneId, WorkspaceId};
use crate::mux::LayoutPanes;
use crate::mux::popup::{PALETTE_POPUP_TITLE, PopupSize};
use crate::mux::tab_name::{TabNameIntent, tmux_window_name};
use crate::mux::width::sidebar_width_off_spec;
use crate::mux::{
    BackgroundViewLaunch, BackgroundViewOptions, ClientFocusOptions, ClientView, CommandSpec,
    CompanionAppendErr, CompanionPaneAppend, DaemonView, MuxBackend, MuxErr, PaneCapture,
    PaneListOptions, PaneListing, PopupOutcome, ReconcileAddErr, ReconcileAddOutcome,
    ReconcilePane, ReconcileScope, Result, ResumeTab, ResumeTabShape, ResumeTabUnconfirmed,
    SessionOptions, SidebarLiveness, SidebarLivenessSource, SidebarPaneOptions, SidebarRecovery,
    SplitDirection, SplitPaneOptions, SplitPlacement, SplitTarget, TabOptions, ViewShown,
    ViewSidebars, WidthSyncOptions, confirm_resume_tab_shapes, ensure_pane_backend,
    execute_close_plan, execute_reconcile_plan, group_reconcile_panes, memoized_version,
    sidebar_serve_argv,
};
use crate::pane::keys::{BRACKET_PASTE_CLOSE, BRACKET_PASTE_OPEN, NamedKey, paste_payload};

struct StackLayoutRead {
    raw: String,
    order: Vec<String>,
    members: Vec<String>,
    open: Option<String>,
    has_floating: bool,
}

impl StackLayoutRead {
    fn layout(&self) -> Result<Layout> {
        if self.has_floating {
            return Err(output_error(Refusal::Floating));
        }
        Layout::parse(&self.raw).ok_or_else(|| output_error("window layout does not parse"))
    }
}

fn warn_stack_join(target: &str, error: &MuxErr) {
    tracing::warn!(
        pane = target,
        error = error as &dyn std::error::Error,
        tags.operation = "tmux.split_pane.beside",
        "could not split beside the stack; joining it instead"
    );
}

pub(super) fn session_birth_env(opts: &SessionOptions) -> BTreeMap<String, String> {
    let mut env = crate::disk::paths::runtime_domain_env();
    env.extend(crate::workspace::pin_env(
        &opts.workspace_id,
        &opts.project_root,
    ));
    env.extend(opts.extra_env.clone());
    if opts.truecolor {
        env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
    }
    env
}

fn server_is_absent(stderr: &str) -> Result<bool> {
    let stderr = stderr.trim();
    if stderr == "no server running" || stderr.starts_with("no server running on ") {
        return Ok(true);
    }
    let Some((socket, reason)) = stderr
        .strip_prefix("error connecting to ")
        .and_then(|text| text.strip_suffix(')'))
        .and_then(|text| text.rsplit_once(" ("))
    else {
        return Ok(false);
    };
    match reason {
        "No such file or directory" => Ok(true),
        "Permission denied" | "Operation not permitted" => Err(MuxErr::SocketConnectDenied {
            mux: MuxName::Tmux,
            socket: socket.into(),
            reason: reason.to_owned(),
        }),
        _ => Ok(false),
    }
}

fn run_session_command(spec: CommandSpec) -> Result<std::process::Output> {
    let output = spec.output_raw_with_timeout(super::super::COMMAND_TIMEOUT)?;
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    server_is_absent(&stderr)?;
    Err(spec.command_error(stderr))
}

fn list_session_panes(
    spec: CommandSpec,
    session: &str,
    timeout: Duration,
) -> Result<std::process::Output> {
    let output = spec.output_raw_with_timeout(timeout)?;
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("can't find session")
        || lower.contains("can't find window")
        || server_is_absent(&stderr)?
    {
        return Err(MuxErr::SessionNotFound {
            session: session.to_owned(),
        });
    }
    Err(spec.command_error(stderr))
}

impl TmuxBackend {
    fn pin_background_window(&self, window: &str) {
        if let Err(err) = self
            .cmd()
            .args(["set-option", "-w", "-t", window, "remain-on-exit", "off"])
            .run()
        {
            tracing::warn!(
                window,
                tags.operation = "tmux.daemon_view.retention",
                error = &err as &dyn std::error::Error,
                "could not pin daemon window to close exited panes",
            );
        }
    }

    fn sweep_dead_background_panes(&self, window: &str) -> Result<bool> {
        let format = concat!(
            "#{pane_id},#{pane_dead},#{s/,/_/g:pane_current_command},",
            "#{s/,/_/g:#{?#{@rimz_title},#{@rimz_title},#{pane_title}}},",
            "#{pane_start_command}",
        );
        let output = self
            .cmd()
            .args(["list-panes", "-t", window, "-F", format])
            .run()?;
        let listing = String::from_utf8_lossy(&output.stdout);
        let mut dead = Vec::new();
        let mut has_live_work = false;
        for line in listing.lines() {
            let fields = line.splitn(5, ',').collect::<Vec<_>>();
            let [pane, exited, command, title, spawn] = fields.as_slice() else {
                return Err(output_error("invalid daemon pane listing"));
            };
            if *exited == "1" {
                dead.push(*pane);
                continue;
            }
            has_live_work |= title.trim() != crate::pane::SIDEBAR_CHROME_TITLE
                && !crate::pane::command_is_sidebar_chrome(command)
                && !spawn_command_is_sidebar_serve(spawn);
        }
        if !has_live_work {
            return Ok(false);
        }
        for pane in dead {
            self.cmd()
                .args([
                    "if-shell",
                    "-F",
                    "-t",
                    pane,
                    "#{&&:#{pane_dead},#{>:#{window_panes},1}}",
                    &format!("kill-pane -t {pane}"),
                ])
                .run()?;
        }
        Ok(true)
    }

    fn split_pane_phased(
        &self,
        opts: SplitPaneOptions,
    ) -> std::result::Result<Option<PaneId>, CompanionAppendErr> {
        let target = match &opts.target {
            SplitTarget::Ambient => None,
            SplitTarget::Pane(pane) | SplitTarget::SessionPane { pane_id: pane, .. } => {
                ensure_pane_backend(pane, MuxName::Tmux)
                    .map_err(CompanionAppendErr::BeforeSpawn)?;
                Some(pane.raw())
            }
            SplitTarget::Session(session) => Some(session.as_str()),
        };
        let mut snapshot = self.cmd().args(["display-message", "-p"]);
        if let Some(target) = target {
            snapshot = snapshot.args(["-t", target]);
        }
        let snapshot = snapshot
            .arg("#{pane_id}|#{@rimz_stack}")
            .run()
            .map_err(CompanionAppendErr::BeforeSpawn)?;
        let snapshot = String::from_utf8_lossy(&snapshot.stdout);
        let (target, mark) = snapshot
            .trim()
            .split_once('|')
            .unwrap_or((snapshot.trim(), ""));
        if target.is_empty() {
            let named = match &opts.target {
                SplitTarget::Ambient => None,
                SplitTarget::Pane(pane) | SplitTarget::SessionPane { pane_id: pane, .. } => {
                    Some(format!("pane `{pane}`"))
                }
                SplitTarget::Session(session) => Some(format!("session `{session}`")),
            };
            if let Some(named) = named {
                return Err(CompanionAppendErr::BeforeSpawn(output_error(format!(
                    "target {named} is absent"
                ))));
            }
        }
        let mut stack = if !mark.is_empty() {
            Some(mark.to_owned())
        } else {
            (opts.placement == SplitPlacement::Stacked).then(|| target.to_owned())
        };
        let mut members = Vec::new();
        if let Some(stack) = &stack {
            if mark.is_empty() {
                members.push(target.to_owned());
            } else if !matches!(opts.placement, SplitPlacement::Directional(_)) {
                members = self
                    .stack_members(target, stack)
                    .map_err(CompanionAppendErr::BeforeSpawn)?;
            }
        }
        let mut beside = None;
        if let SplitPlacement::Directional(direction) = opts.placement
            && let Some(stack_id) = &stack
        {
            match self.read_stack_layout(target, stack_id) {
                Ok(read) => {
                    members = read.members.clone();
                    if members.len() == 1 {
                        self.batch(&["@rimz_stack", "@rimz_stack_open"].map(|option| {
                            vec![
                                "set-option".into(),
                                "-pu".into(),
                                "-t".into(),
                                target.into(),
                                option.into(),
                            ]
                        }))
                        .map_err(CompanionAppendErr::BeforeSpawn)?;
                        stack = None;
                    } else {
                        match read.layout().and_then(|layout| {
                            layout
                                .check_stack(&read.order, &members, read.open.as_deref(), direction)
                                .map_err(output_error)
                        }) {
                            Ok(()) => beside = Some((read, direction)),
                            Err(err) => warn_stack_join(target, &err),
                        }
                    }
                }
                Err(err) => {
                    warn_stack_join(target, &err);
                    members = self
                        .stack_members(target, stack_id)
                        .map_err(CompanionAppendErr::BeforeSpawn)?;
                }
            }
        }
        if stack.is_some() && beside.is_none() {
            let mut commands = members
                .iter()
                .map(|pane| {
                    vec![
                        "set-option".into(),
                        "-pu".into(),
                        "-t".into(),
                        pane.clone(),
                        "@rimz_stack_open".into(),
                    ]
                })
                .collect::<Vec<_>>();
            if members.len() > 1 {
                commands.push(vec![
                    "resize-pane".into(),
                    "-t".into(),
                    target.into(),
                    "-y".into(),
                    "100%".into(),
                ]);
            }
            self.batch(&commands)
                .map_err(CompanionAppendErr::BeforeSpawn)?;
        }
        let (flag, before_target) = if let Some((_, direction)) = &beside {
            ("-h", *direction == SplitDirection::Left)
        } else {
            match opts.placement {
                SplitPlacement::Directional(SplitDirection::Left)
                | SplitPlacement::Rejoin(SplitDirection::Left) => ("-h", true),
                SplitPlacement::Directional(SplitDirection::Right)
                | SplitPlacement::Rejoin(SplitDirection::Right) => ("-h", false),
                SplitPlacement::Directional(SplitDirection::Down)
                | SplitPlacement::Rejoin(SplitDirection::Down)
                | SplitPlacement::Stacked => ("-v", false),
            }
        };
        let split_target = if beside.is_some() {
            if before_target {
                members.first()
            } else {
                members.last()
            }
            .map(String::as_str)
            .unwrap_or(target)
        } else {
            target
        };
        let title = opts.title;
        let mut spec = self.cmd().args([
            "split-window",
            flag,
            "-P",
            "-F",
            "#{pane_id}",
            "-t",
            split_target,
        ]);
        if before_target {
            spec = spec.arg("-b");
        }
        if !opts.focus {
            spec = spec.arg("-d");
        }
        for (key, value) in &opts.env {
            spec = spec.args(["-e".to_owned(), format!("{key}={value}")]);
        }
        if let Some(cwd) = opts.cwd {
            spec = spec.args(["-c".to_owned(), format_literal(&cwd)]);
        }
        if let Some(command) = opts.command {
            spec = spec.args(command);
        }
        let output = spec.run().map_err(CompanionAppendErr::Spawn)?;
        let pane_id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if pane_id.is_empty() {
            return Err(CompanionAppendErr::Spawn(output_error(
                "split-window did not print a pane id",
            )));
        }
        let pane = PaneId::from_parts(MuxName::Tmux, &pane_id);
        if opts.close_on_exit
            && let Err(err) = self.close_pane_on_exit(&pane)
        {
            tracing::warn!(
                pane = %pane,
                tags.operation = "tmux.split_pane.retention",
                error = &err as &dyn std::error::Error,
                "could not pin the spawned pane to close on exit",
            );
        }
        if let Some(title) = title {
            self.set_pane_rimz_title(&pane_id, &title);
        }
        if let Some((before, direction)) = &beside
            && let Some(stack_id) = &stack
        {
            match self.apply_stack_beside(split_target, before, stack_id, &pane_id, *direction) {
                Ok(()) => stack = None,
                Err(err) => warn_stack_join(split_target, &err),
            }
        }
        if let Some(stack) = stack {
            let members = if beside.is_some() || !mark.is_empty() {
                self.stack_members(&pane_id, &stack)
            } else {
                Ok(members)
            };
            let marked = members.and_then(|mut members| {
                let resize_open = members.len() > 1 || flag == "-v";
                members.push(pane_id.clone());
                self.mark_stack(&members, &stack, &pane_id, true, resize_open)
            });
            if let Err(err) = marked {
                tracing::warn!(
                    pane = %pane_id,
                    tags.operation = "tmux.split_pane.mark_stack",
                    error = &err as &dyn std::error::Error,
                    "could not mark the stacked pane",
                );
            }
        }
        Ok(Some(pane))
    }

    pub(super) fn global_mux_context_removal_command(&self) -> CommandSpec {
        let commands = crate::mux::AMBIENT_MUX_ENV
            .into_iter()
            .chain(crate::mux::REMOTE_CLIENT_ENV)
            .map(|key| {
                ["set-environment", "-g", "-r", key]
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            })
            .collect::<Vec<_>>();
        self.batch_spec(&commands)
    }

    pub(super) fn new_session_command(
        &self,
        opts: &SessionOptions,
        env: &BTreeMap<String, String>,
    ) -> CommandSpec {
        let mut spec = self.cmd().without_mux_context().args([
            "new-session".to_owned(),
            "-d".to_owned(),
            "-s".to_owned(),
            opts.session_name.clone(),
            "-c".to_owned(),
            format_literal(&opts.cwd.to_string_lossy()),
        ]);
        for key in crate::mux::REMOTE_CLIENT_ENV {
            spec = spec.env_remove(key);
        }
        for (key, value) in env {
            spec = spec.args(["-e".to_owned(), format!("{key}={value}")]);
        }
        if let Some((cols, rows)) = opts.detected_size {
            spec = spec.args([
                "-x".to_owned(),
                cols.to_string(),
                "-y".to_owned(),
                rows.to_string(),
            ]);
        }
        spec
    }

    fn converge_live_sidebar_geometries(
        &self,
        opts: &WidthSyncOptions,
        geometries: &[TmuxPaneGeometry],
        only: &HashSet<String>,
    ) -> usize {
        let mut by_window: HashMap<&str, Vec<&TmuxPaneGeometry>> = HashMap::new();
        for geometry in geometries {
            by_window
                .entry(&geometry.window_id)
                .or_default()
                .push(geometry);
        }
        let mut resized = 0;
        for window in by_window.into_values() {
            if window.len() < 2 {
                continue;
            }
            let sidebars: Vec<_> = window
                .into_iter()
                .filter(|geometry| geometry.is_sidebar)
                .collect();
            let [geometry] = sidebars.as_slice() else {
                continue;
            };
            if !only.contains(&geometry.pane_id) {
                continue;
            }
            let view_cols = u16::try_from(geometry.window_width).unwrap_or(u16::MAX);
            let target = u64::from(opts.target.cols(Some(view_cols)).get());
            if !sidebar_width_off_spec(geometry.pane_width, target, 1) {
                continue;
            }
            match self
                .cmd()
                .args([
                    "resize-pane".to_owned(),
                    "-t".to_owned(),
                    geometry.pane_id.clone(),
                    "-x".to_owned(),
                    target.to_string(),
                ])
                .run()
            {
                Ok(_) => resized += 1,
                Err(err) => tracing::warn!(
                    session = %opts.session_name,
                    pane = %geometry.pane_id,
                    tags.operation = "tmux.converge.resize_sidebar",
                    error = &err as &dyn std::error::Error,
                    "sidebar width convergence failed; leaving it for the next pass",
                ),
            }
        }
        resized
    }

    fn sidebar_views(
        &self,
        session_name: &str,
        live: &dyn SidebarLivenessSource,
    ) -> Result<(Vec<ViewSidebars>, SidebarLiveness)> {
        let panes = self.list_panes(PaneListOptions {
            session_name: Some(session_name.to_owned()),
            ..Default::default()
        })?;
        let live = live.sample();
        let views = group_reconcile_panes(panes.panes.iter().filter_map(|pane| {
            if pane.session_name != session_name {
                return None;
            }
            let view = pane.view_id.clone()?;
            Some(ReconcilePane {
                view,
                pane_id: pane.pane_id.clone(),
                is_sidebar: pane.is_rimz_sidebar(),
            })
        }));
        Ok((views, live))
    }
}

impl MuxBackend for TmuxBackend {
    fn open_popup(&self, request: &crate::mux::PopupRequest) -> Result<PopupOutcome> {
        let mut spec = self.cmd().arg("display-popup");
        if let Some(client) = &request.client {
            spec = spec.args(["-c", client]);
        }
        if let Some(pane) = &request.anchor_pane {
            ensure_pane_backend(pane, MuxName::Tmux)?;
            spec = spec.args(["-t", pane.raw()]);
        }
        let area = request
            .client
            .as_deref()
            .and_then(|client| self.popup_area(client));
        let [width, height] = PopupSize::resolve(&request.size, area).words();
        spec = spec
            .args([
                "-E",
                "-w",
                &width,
                "-h",
                &height,
                "-T",
                PALETTE_POPUP_TITLE,
                "-d",
            ])
            .arg(format_literal(&request.cwd.to_string_lossy()))
            .arg(&request.program)
            .args(&request.args);
        let output = spec
            .to_command()
            .stdin(std::process::Stdio::null())
            .output()?;
        let refusal = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() && !refusal.trim().is_empty() {
            return Err(output_error(refusal.trim()));
        }
        if !output.status.success() {
            tracing::debug!(status = %output.status, "palette popup job exited unsuccessfully");
        }
        Ok(PopupOutcome::Opened)
    }

    fn close_pane_on_exit(&self, pane: &PaneId) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        self.cmd()
            .args([
                "set-option",
                "-p",
                "-t",
                pane.raw(),
                "remain-on-exit",
                "off",
            ])
            .run()
            .map(|_| ())
    }

    fn lagging_views(&self, session: &str) -> Result<Option<crate::mux::LaggingViews>> {
        self.read_lagging_views(session)
    }

    fn lagging_view(
        &self,
        session: &str,
        pane: &PaneId,
    ) -> Result<Option<crate::mux::LaggingView>> {
        self.read_lagging_view(session, pane)
    }

    fn fit_views(
        &self,
        views: &[crate::ids::ViewId],
        target: crate::mux::ViewSize,
        sidebar_cols: std::num::NonZeroU16,
    ) -> Result<Vec<crate::mux::ViewFit>> {
        self.fit_hidden_views(views, target, sidebar_cols)
    }

    fn pane_content_size(
        &self,
        pane: &PaneId,
        _session: Option<&str>,
        timeout: Duration,
    ) -> Result<Option<crate::mux::PaneContentSize>> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        let output = match self
            .cmd()
            .args([
                "display-message",
                "-p",
                "-t",
                pane.raw(),
                "#{pane_height} #{pane_width}",
            ])
            .run_with_timeout(timeout)
        {
            Ok(output) => output,
            Err(MuxErr::Command { stderr, .. }) if stderr.contains("can't find pane") => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let mut fields = text.split_whitespace();
        let rows = fields.next().and_then(|value| value.parse::<u16>().ok());
        let cols = fields.next().and_then(|value| value.parse::<u16>().ok());
        let (Some(rows), Some(cols), None) = (rows, cols, fields.next()) else {
            return Err(output_error(format!(
                "invalid pane content geometry: {text:?}"
            )));
        };
        Ok(Some(crate::mux::PaneContentSize { rows, cols }))
    }

    fn name(&self) -> MuxName {
        MuxName::Tmux
    }

    fn ensure_session(&self, opts: &SessionOptions) -> Result<()> {
        self.ensure_endpoint_ready()?;
        match run_session_command(self.global_mux_context_removal_command()) {
            Ok(_) => {}
            Err(MuxErr::Command { stderr, .. }) if server_is_absent(&stderr)? => {}
            Err(err) => return Err(err),
        }
        let env = session_birth_env(opts);
        let born = match self.new_session_command(opts, &env).run() {
            Ok(_) => {
                self.verify_birth_cwd(&opts.session_name, &opts.cwd)?;
                true
            }
            Err(MuxErr::Command { stderr, .. })
                if stderr.to_ascii_lowercase().contains("duplicate session") =>
            {
                false
            }
            Err(err) => return Err(err),
        };
        run_session_command(self.global_mux_context_removal_command())?;
        for (key, value) in &env {
            if !born
                && opts.birth_env_keys.contains(&key.as_str())
                && self
                    .cmd()
                    .args(["show-environment", "-t", &opts.session_name, key])
                    .run()
                    .is_ok()
            {
                continue;
            }
            self.cmd()
                .args(["set-environment", "-t", &opts.session_name, key, value])
                .run()?;
        }
        self.apply_room_options(&opts.session_name, &opts.config)
    }

    fn attach_command(
        &self,
        name: &str,
        _config: &crate::config::MultiplexerConfig,
    ) -> CommandSpec {
        self.attach_existing_command(name)
    }

    fn attach_existing_command(&self, name: &str) -> CommandSpec {
        self.cmd().args(["attach", "-t", name])
    }

    fn attach_readonly_command(&self, name: &str) -> CommandSpec {
        self.cmd()
            .args(["attach", "-t", name, "-r", "-f", "ignore-size"])
    }

    fn detach(&self, name: &str) -> Result<()> {
        self.cmd()
            .args(["detach-client", "-s", name])
            .run()
            .map(|_| ())
    }

    fn kill_session(&self, name: &str) -> Result<()> {
        match run_session_command(self.cmd().args(["kill-session", "-t", name])) {
            Ok(_) => Ok(()),
            Err(MuxErr::Command { stderr, .. })
                if stderr.to_ascii_lowercase().contains("can't find session")
                    || server_is_absent(&stderr)? =>
            {
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn list_sessions_within(&self, timeout: Duration) -> Result<Vec<String>> {
        let spec = self.cmd().args(["list-sessions", "-F", "#{session_name}"]);
        let output = spec.output_raw_with_timeout(timeout)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if server_is_absent(&stderr)? {
                return Ok(Vec::new());
            }
            return Err(spec.command_error(stderr.into_owned()));
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect())
    }

    fn list_panes(&self, opts: PaneListOptions) -> Result<PaneListing> {
        let timeout = opts
            .command_timeout
            .unwrap_or(super::super::COMMAND_TIMEOUT);
        let observed_at_ms = crate::utils::time::unix_now_ms();
        let output = match opts.session_name.as_deref() {
            Some(session) => {
                list_session_panes(self.list_panes_command(Some(session)), session, timeout)?
            }
            None => self.list_panes_command(None).run_with_timeout(timeout)?,
        };
        let mut panes = Vec::new();
        let mut views = BTreeMap::new();
        let mut positions = BTreeMap::new();
        for (pane, naming, position) in String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(parse_pane_line)
        {
            if let Some(view_id) = &pane.view_id {
                views.entry(view_id.clone()).or_insert(naming);
                if let Some(position) = position {
                    positions.insert(view_id.clone(), position);
                }
            }
            panes.push(pane);
        }
        Ok(PaneListing {
            authoritative: true,
            panes,
            views: views.into_iter().collect(),
            positions: positions.into_iter().collect(),
            observed_at_ms,
            session_focus: None,
            client_view: None,
            client_sample_withheld: false,
        })
    }

    fn client_view(&self, opts: ClientFocusOptions) -> Result<ClientView> {
        let timeout = opts
            .command_timeout
            .unwrap_or(super::super::COMMAND_TIMEOUT);
        let spec = self.client_view_command(opts.session_name.as_deref());
        let output = spec.run_with_timeout(timeout)?;
        Ok(parse_client_view(&output.stdout))
    }

    fn split_pane(&self, opts: SplitPaneOptions) -> Result<Option<PaneId>> {
        self.split_pane_phased(opts).map_err(|err| match err {
            CompanionAppendErr::BeforeSpawn(err) | CompanionAppendErr::Spawn(err) => err,
        })
    }

    fn append_companion_pane(
        &self,
        mut opts: SplitPaneOptions,
    ) -> std::result::Result<CompanionPaneAppend, CompanionAppendErr> {
        let SplitTarget::SessionPane {
            pane_id: anchor, ..
        } = &opts.target
        else {
            return Ok(CompanionPaneAppend::Full);
        };
        let Some(target) = self
            .companion_append_target(anchor)
            .map_err(CompanionAppendErr::BeforeSpawn)?
        else {
            return Ok(CompanionPaneAppend::Full);
        };
        opts.target = SplitTarget::Pane(target);
        opts.placement = SplitPlacement::Stacked;
        opts.focus = false;
        self.split_pane_phased(opts)?;
        Ok(CompanionPaneAppend::Opened)
    }

    fn focus_pane(&self, pane: &PaneId, session: Option<&str>) -> Result<()> {
        let _ = session;
        ensure_pane_backend(pane, MuxName::Tmux)?;
        self.batch(&[
            vec![
                "select-pane".to_owned(),
                "-t".to_owned(),
                pane.raw().to_owned(),
            ],
            vec![
                "select-window".to_owned(),
                "-t".to_owned(),
                pane.raw().to_owned(),
            ],
        ])
    }

    fn toggle_fullscreen(&self, pane: &PaneId, session: Option<&str>) -> Result<()> {
        let _ = session;
        ensure_pane_backend(pane, MuxName::Tmux)?;
        self.cmd()
            .args(["resize-pane", "-Z", "-t", pane.raw()])
            .run()
            .map(|_| ())
    }

    fn nudge_sidebar_width(
        &self,
        _session: &str,
        pane: &PaneId,
        _current_cols: u16,
        target_cols: u16,
    ) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        self.cmd()
            .args([
                "resize-pane",
                "-t",
                pane.raw(),
                "-x",
                &target_cols.to_string(),
            ])
            .run()
            .map(|_| ())
    }

    fn record_sidebar_width_default(&self, session: &str, cols: u16) -> Result<()> {
        let cols = std::num::NonZeroU16::new(cols)
            .ok_or_else(|| output_error("sidebar width must be greater than zero"))?;
        self.cmd()
            .args(sidebar_width_option_set_cmd(session, cols))
            .run()
            .map(|_| ())
    }

    fn apply_room_keymap(
        &self,
        keymap: &crate::config::keys::RoomKeymap,
        rimz_bin: &Path,
    ) -> Result<crate::mux::KeymapBind> {
        self.apply_keymap(keymap, rimz_bin)
    }

    fn capture_pane(
        &self,
        pane: &PaneId,
        _session: &str,
        lines: Option<u16>,
        ansi: bool,
    ) -> Result<PaneCapture> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        let mut spec = self.cmd().args(["capture-pane", "-p", "-t", pane.raw()]);
        if let Some(n) = lines {
            spec = spec.args(["-S".to_owned(), format!("-{n}")]);
        }
        if ansi {
            spec = spec.arg("-e");
        }
        let output = spec.run()?;
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        let (text, lines) = crate::mux::capture_tail(text, lines);
        Ok(PaneCapture {
            pane_id: pane.clone(),
            raw_text: text,
            lines,
        })
    }

    fn send_keys(&self, pane: &PaneId, _session: &str, text: &str) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        self.cmd()
            .args(["send-keys", "-l", "-t", pane.raw(), "--", text])
            .run()
            .map(|_| ())
    }

    fn send_key(&self, pane: &PaneId, _session: &str, key: NamedKey) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        self.cmd()
            .args(["send-keys", "-t", pane.raw(), key.tmux_name()])
            .run()
            .map(|_| ())
    }

    fn paste_text(&self, pane: &PaneId, _session: &str, text: &str) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        let payload = paste_payload(text);
        static NEXT_BUFFER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let buffer = format!(
            "rimz-paste-{}-{}",
            std::process::id(),
            NEXT_BUFFER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut paste = vec![
            "paste-buffer".to_owned(),
            "-d".to_owned(),
            "-r".to_owned(),
            "-b".to_owned(),
            buffer.clone(),
            "-t".to_owned(),
            pane.raw().to_owned(),
        ];
        if super::parse_version(&self.version()?).is_some_and(|version| version >= (3, 7, 0)) {
            paste.push("-S".to_owned());
        }
        let result = self
            .batch_spec(&[
                vec![
                    "load-buffer".to_owned(),
                    "-b".to_owned(),
                    buffer.clone(),
                    "-".to_owned(),
                ],
                paste,
            ])
            .stdin_bytes(format!("{BRACKET_PASTE_OPEN}{payload}{BRACKET_PASTE_CLOSE}").into_bytes())
            .run()
            .map(|_| ());
        if result.is_err() {
            let _ = self.cmd().args(["delete-buffer", "-b", &buffer]).run();
        }
        result
    }

    fn open_sidebar(
        &self,
        opts: &SidebarPaneOptions,
        _background_views: &[DaemonView],
    ) -> Result<()> {
        let command = sidebar_serve_argv(MuxName::Tmux, opts);
        let birth_cols = opts
            .target
            .cols(opts.detected_view_size.map(|(cols, _)| cols));
        let set_hook = after_new_window_hook_set_cmd(opts);
        let set_width = sidebar_width_option_set_cmd(&opts.session_name, birth_cols);
        if opts.pristine_birth {
            let sidebar_pane = self
                .sole_current_window_pane(&opts.session_name)
                .ok()
                .flatten();
            let window_width = self.window_width(&opts.session_name);
            if let (Some(sidebar_pane), Some(window_width)) = (sidebar_pane, window_width) {
                let mut commands = birth_split_commands(
                    &sidebar_pane,
                    birth_cols,
                    window_width,
                    &opts.cwd,
                    &command,
                );
                commands.push(set_width);
                commands.push(set_hook);
                self.batch(&commands)?;
                if let Some(work_pane) = self.birth_work_pane(&opts.session_name, &sidebar_pane)
                    && let Err(err) = self
                        .cmd()
                        .args(birth_shell_cleanup_hook_set_cmd(
                            &opts.session_name,
                            &work_pane,
                        ))
                        .run()
                {
                    tracing::warn!(
                        session = %opts.session_name,
                        tags.operation = "tmux.birth.cleanup_hook",
                        error = &err as &dyn std::error::Error,
                        "installing the birth-shell cleanup hook failed; the first shell may show a stray %",
                    );
                }
                self.seed_resume_windows(opts);
                return Ok(());
            }
            tracing::debug!(
                session = %opts.session_name,
                "tmux pristine birth could not prove single-pane geometry; using non-destructive sidebar split",
            );
        }

        let size = birth_cols.to_string();
        let mut split = vec![
            "split-window".to_owned(),
            "-d".to_owned(),
            "-h".to_owned(),
            "-c".to_owned(),
            "#{session_path}".to_owned(),
            "-l".to_owned(),
            size,
            "-b".to_owned(),
            "-t".to_owned(),
            opts.session_name.clone(),
        ];
        split.extend(command.iter().cloned());

        self.batch(&[split, set_width, set_hook])?;
        self.seed_resume_windows(opts);
        Ok(())
    }

    fn reconcile_sidebars(
        &self,
        opts: &SidebarPaneOptions,
        live: &dyn SidebarLivenessSource,
        scope: ReconcileScope,
    ) -> Result<SidebarRecovery> {
        let converges_existing = scope != ReconcileScope::MountMissing;
        let view_cols = match self.widest_client_size(&opts.session_name) {
            Some((cols, _)) => Some(cols),
            None if converges_existing => opts.detected_view_size.map(|(cols, rows)| {
                self.normalize_detached_geometry(&opts.session_name, cols, rows);
                u64::from(cols)
            }),
            None => None,
        };
        let width_cmd = match view_cols {
            Some(view_cols) => sidebar_width_option_set_cmd(
                &opts.session_name,
                opts.target
                    .cols(Some(u16::try_from(view_cols).unwrap_or(u16::MAX))),
            ),
            None => sidebar_width_option_seed_cmd(&opts.session_name, opts.target.cols(None)),
        };
        let hook_commands = [width_cmd, after_new_window_hook_set_cmd(opts)];
        if let Err(err) = self.batch(&hook_commands) {
            tracing::warn!(
                session = %opts.session_name,
                tags.operation = "tmux.reconcile.install_hook",
                error = &err as &dyn std::error::Error,
                "sidebar reconcile: re-asserting the after-new-window hook failed",
            );
        }
        let (views, live) = self.sidebar_views(&opts.session_name, live)?;
        let plan = super::super::plan_reconcile(&views, &live, scope);
        let planned_closes = plan.close_panes();
        let mutated_views = plan.add_views();
        let mut report = SidebarRecovery::default();
        let build = sidebar_build_identity(opts)?;
        let mut mounted = HashSet::new();
        let failure = execute_reconcile_plan(
            plan,
            &mut report,
            false,
            |window, _replacing| {
                let pane = self.add_sidebar_to_window(opts, window)?;
                match prove_sidebar_mount(opts, MuxName::Tmux, &pane, &build, || {
                    self.kill_pane(&pane)
                }) {
                    MountProof::Verified => {
                        mounted.insert(pane.raw().to_owned());
                        Ok(ReconcileAddOutcome::Verified(pane))
                    }
                    MountProof::Unproven { cleanup } => {
                        let error = MuxErr::SidebarMountUnproven {
                            pane: format!("pane `{pane}`"),
                            view: format!("window `{window}`"),
                        };
                        Err(ReconcileAddErr::unproven(error, pane, cleanup))
                    }
                }
            },
            |pane| self.kill_pane(pane),
        );
        if let Some(failure) = &failure {
            tracing::warn!(
                session = %opts.session_name,
                view = %failure.view,
                tags.operation = "tmux.reconcile.transaction",
                error = &failure.error as &dyn std::error::Error,
                "sidebar repair aborted; leaving remaining views unchanged",
            );
        }
        let survivors: HashSet<String> = views
            .iter()
            .filter(|_| converges_existing)
            .filter(|view| view.sidebar_panes.len() == 1)
            .filter(|view| !mutated_views.contains(&view.view))
            .filter_map(|view| {
                let pane = view.sidebar_panes.first()?;
                (!planned_closes.contains(pane)).then(|| pane.raw().to_owned())
            })
            .chain(mounted)
            .collect();
        if failure.is_none() && view_cols.is_some() && !survivors.is_empty() {
            match self.session_pane_geometries(&opts.session_name) {
                Ok(geometries) => {
                    let sync = WidthSyncOptions {
                        session_name: opts.session_name.clone(),
                        workspace_id: opts.workspace_id.clone(),
                        target: opts.target,
                        max_percent: opts.max_percent,
                    };
                    report.redocked +=
                        self.converge_live_sidebar_geometries(&sync, &geometries, &survivors);
                }
                Err(err) => tracing::warn!(
                    session = %opts.session_name,
                    tags.operation = "tmux.reconcile.list_geometry",
                    error = &err as &dyn std::error::Error,
                    "sidebar reconcile: probing pane geometry failed; leaving widths unchanged",
                ),
            }
        }
        Ok(report)
    }

    fn close_duplicate_sidebars(
        &self,
        session_name: &str,
        _workspace_id: &WorkspaceId,
        live: &dyn SidebarLivenessSource,
    ) -> Result<SidebarRecovery> {
        let (views, live) = self.sidebar_views(session_name, live)?;
        let plan = super::super::plan_reconcile(&views, &live, ReconcileScope::CloseDuplicates);
        let mut report = SidebarRecovery::default();
        if let Some(failure) = execute_close_plan(plan, &mut report, |pane| self.kill_pane(pane)) {
            tracing::warn!(
                session = %session_name,
                view = %failure.view,
                tags.operation = "tmux.reconcile.close_duplicates",
                error = &failure.error as &dyn std::error::Error,
                "duplicate sidebar close aborted; leaving remaining views unchanged",
            );
        }
        Ok(report)
    }

    fn open_background_view(&self, opts: &BackgroundViewOptions) -> Result<BackgroundViewLaunch> {
        let session = &opts.sidebar.session_name;
        let lookup = self.session_window_lookup(session, &opts.view.name)?;
        let existing_window = lookup.matching;
        if let Some(window) = existing_window.as_deref() {
            self.pin_background_window(window);
            let has_live_work = match self.sweep_dead_background_panes(window) {
                Ok(live) => live,
                Err(err) => {
                    tracing::warn!(
                        window,
                        tags.operation = "tmux.daemon_view.sweep",
                        error = &err as &dyn std::error::Error,
                        "could not sweep exited daemon panes; leaving them for the next start",
                    );
                    true
                }
            };
            if has_live_work {
                if opts.view.lead {
                    self.lead_window(session, window);
                }
                return Ok(BackgroundViewLaunch::AlreadyRunning);
            }
        }
        let Some((first_pane, rest_panes)) = opts.view.panes.split_first() else {
            return Err(output_error("background view has no panes"));
        };
        let anchor_window = (!opts.view.lead)
            .then_some(lookup.last.as_deref())
            .flatten();
        let opened = self.open_named_window_after(
            session,
            &opts.view.name,
            &first_pane.cwd,
            &first_pane.argv,
            anchor_window,
            &BTreeMap::new(),
        )?;
        self.pin_background_window(&opened.window_id);
        if let Some(window) = existing_window
            && let Err(err) = self
                .cmd()
                .args([
                    "if-shell",
                    "-F",
                    "-t",
                    &window,
                    "#{>:#{session_windows},1}",
                    &format!("kill-window -t {window}"),
                ])
                .run()
        {
            tracing::warn!(
                window,
                tags.operation = "tmux.daemon_view.replace",
                error = &err as &dyn std::error::Error,
                "could not remove the dead daemon window after replacement",
            );
        }
        let first_pane_id = opened.first_pane;
        self.append_equal_host_columns(
            &first_pane_id,
            opts.view.panes.len(),
            rest_panes,
            "split-window did not print a background pane id",
        )?;
        if !rest_panes.is_empty()
            && let Err(err) = self
                .cmd()
                .args(["select-pane".to_owned(), "-t".to_owned(), first_pane_id])
                .run()
        {
            tracing::warn!(
                session = %session,
                view = %opts.view.name,
                tags.operation = "tmux.daemon_view.focus",
                error = &err as &dyn std::error::Error,
                "could not focus the first background pane",
            );
        }
        if opts.view.lead {
            self.lead_window(session, &opened.window_id);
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
        let listing = match self.list_panes(PaneListOptions {
            session_name: Some(session.to_owned()),
            ..PaneListOptions::default()
        }) {
            Ok(listing) => listing,
            Err(err) => {
                return vec![Err(ResumeTabUnconfirmed::Unlisted(err.to_string())); tabs.len()];
            }
        };
        let dead = match self
            .cmd()
            .args([
                "list-panes",
                "-s",
                "-t",
                session,
                "-f",
                "#{pane_dead}",
                "-F",
                "#{pane_id}",
            ])
            .run()
        {
            Ok(output) => String::from_utf8_lossy(&output.stdout).into_owned(),
            Err(err) => {
                return vec![Err(ResumeTabUnconfirmed::Unlisted(err.to_string())); tabs.len()];
            }
        };
        let config = crate::config::MachineConfig::load_lenient();
        let owned_windows: HashSet<&str> = listing
            .views
            .iter()
            .filter_map(|(window, naming)| naming.owner.is_some().then_some(window.as_str()))
            .collect();
        let mut windows: Vec<(&str, ResumeTabShape)> = Vec::new();
        for pane in &listing.panes {
            let (Some(window), Some(name)) = (pane.view_id.as_deref(), pane.view_name.as_deref())
            else {
                continue;
            };
            if !owned_windows.contains(window) {
                continue;
            }
            let work = usize::from(
                !pane.is_rimz_sidebar()
                    && !pane.is_floating
                    && !dead.lines().any(|id| id.trim() == pane.pane_id.raw()),
            );
            match windows.iter_mut().find(|(id, _)| *id == window) {
                Some((_, shape)) => shape.panes += work,
                None => windows.push((
                    window,
                    ResumeTabShape {
                        name: crate::theme::strip_status_glyph_suffix(name, &config.theme)
                            .to_owned(),
                        panes: work,
                    },
                )),
            }
        }
        let live = windows
            .into_iter()
            .map(|(_, shape)| shape)
            .collect::<Vec<_>>();
        let planned = tabs
            .iter()
            .map(|tab| ResumeTabShape {
                name: tmux_window_name(&tab.label).replace(',', "_"),
                panes: tab.pane_count(),
            })
            .collect::<Vec<_>>();
        confirm_resume_tab_shapes(&planned, &live)
    }

    fn open_tab(&self, opts: &TabOptions) -> Result<()> {
        let first = opts.panes.leading_pane("tmux")?;
        let opened = self.open_named_window(
            &opts.sidebar.session_name,
            &opts.title,
            &opts.sidebar.cwd,
            &first.argv,
            opts.after.as_ref(),
            &opts.env,
        )?;
        let window_id = opened.window_id;
        let first_pane = opened.first_pane;
        if let Some(name) = &first.name {
            self.set_pane_rimz_title(&first_pane, name);
        }

        let normalized = self.normalize_tab_birth_width(&window_id, &first_pane, &opts.sidebar);

        let split_result =
            self.split_layout_columns(&first_pane, &opts.sidebar.cwd, &opts.panes, &opts.env);
        if normalized {
            self.restore_window_autosize(&window_id);
        }
        let founders = split_result?;
        self.cmd()
            .args(Self::window_owner_args(&window_id, &opts.title, &founders))
            .run()?;

        if opts.focus {
            self.cmd()
                .args(["select-window".to_owned(), "-t".to_owned(), window_id])
                .run()?;
        }
        Ok(())
    }

    fn show_view(&self, session: &str, name: &str) -> Result<ViewShown> {
        let Some(window) = self.session_window_lookup(session, name)?.matching else {
            return Ok(ViewShown::Absent);
        };
        self.cmd().args(["select-window", "-t", &window]).run()?;
        Ok(ViewShown::Shown)
    }

    fn rename_tab(
        &self,
        _session: &str,
        anchor: &PaneId,
        name: &str,
        intent: TabNameIntent,
    ) -> Result<()> {
        let command = match &intent {
            TabNameIntent::Claim { pane_name } => {
                self.claim_window_command(anchor, name, pane_name)?
            }
            TabNameIntent::Rebuild { base, .. } => {
                self.rebuild_window_command(anchor, name, base)?
            }
            TabNameIntent::Status { .. } | TabNameIntent::Rest { .. } => {
                self.rename_window_command(anchor, name)?
            }
            TabNameIntent::Release { .. } => self.release_window_command(anchor, name)?,
        };
        let command = match intent.observed() {
            Some(observed) => self.window_name_guarded_command(anchor, observed, name, &command)?,
            None => command,
        };
        command
            .run_with_timeout(super::super::TAB_RENAME_TIMEOUT)
            .map(|_| ())
    }

    fn close_pane(&self, _session: &str, pane: &PaneId) -> Result<()> {
        self.kill_pane(pane)
    }

    fn close_tab_of_pane(&self, _session: &str, pane: &PaneId) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        self.cmd()
            .args(["kill-window", "-t", pane.raw()])
            .run()
            .map(|_| ())
    }

    fn close_view_floating_panes(&self, session: &str, anchor: &PaneId) -> Result<Vec<PaneId>> {
        ensure_pane_backend(anchor, MuxName::Tmux)?;
        let output = self
            .cmd()
            .args([
                "list-panes",
                "-t",
                anchor.raw(),
                "-F",
                "#{pane_id},#{pane_floating_flag}",
            ])
            .run()?;
        let mut closed = Vec::new();
        for pane in parse_floating_pane_ids(&output.stdout) {
            match self.kill_pane(&pane) {
                Ok(()) => closed.push(pane),
                Err(err) => tracing::warn!(
                    session,
                    pane = %pane,
                    tags.operation = "tmux.close_floating_pane",
                    error = &err as &dyn std::error::Error,
                    "could not close floating pane during sidebar self-close",
                ),
            }
        }
        Ok(closed)
    }

    fn version(&self) -> Result<String> {
        memoized_version(&self.version, &self.cmd().arg("-V"))
    }
}

impl TmuxBackend {
    fn stack_members(&self, target: &str, stack: &str) -> Result<Vec<String>> {
        let output = self
            .cmd()
            .args([
                "list-panes",
                "-t",
                target,
                "-F",
                "#{pane_id}|#{@rimz_stack}",
            ])
            .run()?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let (id, mark) = line.split_once('|')?;
                (mark == stack).then(|| id.to_owned())
            })
            .collect())
    }

    fn read_stack_layout(&self, target: &str, stack: &str) -> Result<StackLayoutRead> {
        let output = self
            .batch_spec(&[
                vec![
                    "display-message".into(),
                    "-p".into(),
                    "-t".into(),
                    target.into(),
                    "#{window_layout}".into(),
                ],
                vec![
                    "list-panes".into(),
                    "-t".into(),
                    target.into(),
                    "-F".into(),
                    "#{pane_id}|#{pane_floating_flag}|#{@rimz_stack}|#{@rimz_stack_open}".into(),
                ],
            ])
            .run()?;
        let output = String::from_utf8_lossy(&output.stdout);
        let mut lines = output.lines();
        let raw = lines
            .next()
            .ok_or_else(|| output_error("window layout is missing"))?
            .to_owned();
        let mut order = Vec::new();
        let mut members = Vec::new();
        let mut open = None;
        let mut has_floating = false;
        for line in lines {
            let fields = line.split('|').collect::<Vec<_>>();
            let [id, floating, mark, expanded] = fields.as_slice() else {
                return Err(output_error("invalid pane-list snapshot"));
            };
            has_floating |= !floating.is_empty() && *floating != "0";
            order.push((*id).to_owned());
            if *mark == stack {
                members.push((*id).to_owned());
                if *expanded == "1" && open.replace((*id).to_owned()).is_some() {
                    return Err(output_error("stack has multiple open members"));
                }
            }
        }
        Ok(StackLayoutRead {
            raw,
            order,
            members,
            open,
            has_floating,
        })
    }

    fn apply_stack_beside(
        &self,
        target: &str,
        before: &StackLayoutRead,
        stack: &str,
        newcomer: &str,
        direction: SplitDirection,
    ) -> Result<()> {
        let after = self.read_stack_layout(target, stack)?;
        if after.members != before.members {
            return Err(output_error("stack membership changed during the split"));
        }
        let after_layout = after.layout()?;
        after_layout
            .check_split_order(
                &after.order,
                &before.order,
                target,
                newcomer,
                direction == SplitDirection::Left,
            )
            .map_err(output_error)?;
        let before_layout = before.layout()?;
        after_layout
            .check_split_geometry(&before_layout, target, newcomer)
            .map_err(output_error)?;
        let layout = before_layout
            .beside_stack(
                &before.order,
                &before.members,
                before.open.as_deref(),
                newcomer,
                direction,
            )
            .map_err(output_error)?
            .legacy();
        let applied = "rimz-stack-layout-applied";
        let guard = "@rimz_stack_layout_guard";
        let unchanged = format!("#{{==:#{{window_layout}},#{{{guard}}}}}");
        let apply = format!(
            "select-layout -t {target} '{layout}' ; display-message -p -t {target} '{applied}'"
        );
        let output = self
            .batch_spec(&[
                vec![
                    "set-option".into(),
                    "-w".into(),
                    "-t".into(),
                    target.into(),
                    guard.into(),
                    after.raw,
                ],
                vec![
                    "if-shell".into(),
                    "-F".into(),
                    "-t".into(),
                    target.into(),
                    unchanged,
                    apply,
                ],
                vec![
                    "set-option".into(),
                    "-wu".into(),
                    "-t".into(),
                    target.into(),
                    guard.into(),
                ],
            ])
            .run();
        if output.is_err() {
            let _ = self
                .cmd()
                .args(["set-option", "-wu", "-t", target, guard])
                .run();
        }
        let output = output?;
        if !String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == applied)
        {
            return Err(output_error(
                "window layout changed before the guarded apply",
            ));
        }
        Ok(())
    }

    pub(super) fn split_layout_columns(
        &self,
        first_pane: &str,
        cwd: &Path,
        panes: &LayoutPanes,
        env: &BTreeMap<String, String>,
    ) -> Result<Vec<String>> {
        let Some((first_column, rest_columns)) = panes.columns.split_first() else {
            return Ok(vec![first_pane.to_owned()]);
        };
        let mut column_rows = vec![first_column.split_leading("tmux")?.1];
        let mut column_tops = Vec::with_capacity(rest_columns.len());
        for column in rest_columns {
            let (top, rows) = column.split_leading("tmux")?;
            column_tops.push(top);
            column_rows.push(rows);
        }
        let mut anchors = vec![first_pane.to_owned()];
        anchors.extend(self.split_even_run(
            SplitAxis::Columns,
            first_pane,
            cwd,
            &column_tops,
            env,
        )?);
        let mut layout_order = Vec::new();
        for ((anchor, rows), column) in anchors.iter().zip(column_rows).zip(&panes.columns) {
            let rows = rows.iter().collect::<Vec<_>>();
            let start = layout_order.len();
            layout_order.push(anchor.clone());
            layout_order.extend(self.split_even_run(SplitAxis::Rows, anchor, cwd, &rows, env)?);
            if column.stacked {
                let members = &layout_order[start..];
                let open = panes
                    .focus_position()
                    .checked_sub(start)
                    .and_then(|index| members.get(index))
                    .unwrap_or(members.last().unwrap_or(anchor));
                self.mark_stack(members, anchor, open, false, true)?;
            }
        }
        let focus_position = panes.focus_position();
        if focus_position > 0 {
            self.cmd()
                .args(["select-pane", "-t", &layout_order[focus_position]])
                .run()?;
        }
        Ok(layout_order)
    }

    fn mark_stack(
        &self,
        members: &[String],
        stack: &str,
        open: &str,
        keep_focus: bool,
        resize_open: bool,
    ) -> Result<()> {
        let mut commands = stack_hook_commands();
        for pane in members {
            commands.push(vec![
                "set-option".into(),
                "-p".into(),
                "-t".into(),
                pane.clone(),
                "@rimz_stack".into(),
                stack.into(),
            ]);
            commands.push(vec![
                "set-option".into(),
                "-pu".into(),
                "-t".into(),
                pane.clone(),
                "@rimz_stack_open".into(),
            ]);
        }
        let open = if keep_focus {
            let focused = members
                .iter()
                .map(|pane| {
                    [
                        "#{?#{&&:#{pane_active},#{==:#{pane_id},",
                        pane,
                        "}},#{pane_id},}",
                    ]
                    .concat()
                })
                .collect::<String>();
            let focused = format!("#{{P:{focused}}}");
            format!("#{{?{focused},{focused},{open}}}")
        } else {
            open.to_owned()
        };
        let mut open_command = format!("set-option -p -t {open} @rimz_stack_open 1");
        if resize_open {
            open_command.push_str(&format!(
                " ; if-shell -F '#{{!=:#{{window_zoomed_flag}},1}}' {{ resize-pane -t {open} -y #{{window_height}} }}"
            ));
        }
        commands.push(vec![
            "run-shell".into(),
            "-C".into(),
            "-t".into(),
            members[0].clone(),
            open_command,
        ]);
        self.batch(&commands)
    }

    fn session_pane_ids(&self, session: &str) -> Result<Vec<String>> {
        let output = self
            .cmd()
            .args(["list-panes", "-t", session, "-F", "#{pane_id}"])
            .run()?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect())
    }

    fn sole_current_window_pane(&self, session: &str) -> Result<Option<String>> {
        let panes = self.session_pane_ids(session)?;
        Ok(match panes.as_slice() {
            [pane] => Some(pane.clone()),
            _ => None,
        })
    }

    fn birth_work_pane(&self, session: &str, sidebar_pane: &str) -> Option<String> {
        self.session_pane_ids(session)
            .ok()?
            .into_iter()
            .find(|id| id != sidebar_pane)
    }

    pub(super) fn list_panes_command(&self, session_name: Option<&str>) -> CommandSpec {
        let format = "#{s/,/_/g:session_name},#{window_id},#{pane_id},#{s/,/_/g:pane_current_command},#{s/,/_/g:pane_current_path},#{pane_pid},#{s/,/_/g:window_name},#{s/,/_/g:#{?#{@rimz_title},#{@rimz_title},#{pane_title}}},#{pane_floating_flag},#{s/,/_/g:pane_start_command},#{automatic-rename},#{s/,/_/g:@rimz_tab_base},#{@rimz_tab_founders},#{window_index}";
        match session_name {
            Some(session) => self
                .cmd()
                .args(["list-panes", "-s", "-t", session, "-F", format]),
            None => self.cmd().args(["list-panes", "-a", "-F", format]),
        }
    }

    pub(super) fn client_view_command(&self, session_name: Option<&str>) -> CommandSpec {
        let format = concat!(
            "#{client_name}|#{pane_id}|#{client_activity}|",
            "#{client_key_table}|#{pane_mode}|#{client_flags}",
        );
        let mut spec = self.cmd().args(["list-clients", "-F", format]);
        if let Some(session) = session_name {
            spec = spec.args(["-t", session]);
        }
        spec
    }
}
