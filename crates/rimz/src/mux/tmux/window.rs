use std::collections::BTreeMap;
use std::path::Path;

use crate::ids::{MuxName, PaneId};
use crate::mux::PaneRect;
use crate::mux::popup::PopupArea;
use crate::mux::tab_name::tmux_window_name;
use crate::mux::{
    CommandSpec, HostPane, MuxErr, Result, SidebarPaneOptions, ensure_pane_backend,
    sidebar_serve_argv,
};

use super::options::{
    RIMZ_ORIGIN_OPTION, RIMZ_TAB_BASE_OPTION, RIMZ_TAB_FOUNDERS_OPTION, RIMZ_TITLE_LEAD_OPTION,
    RIMZ_TITLE_OPTION, RIMZ_TITLE_REST_OPTION, spawn_command_is_sidebar_serve, window_option_argv,
};
use super::parse::parse_new_window_ids;
use super::status::swap_window_commands;
use super::{TmuxBackend, format_literal, join_commands, output_error};

const RENAME_OBSERVED_OPTION: &str = "@rimz_rename_observed";
const RENAME_TARGET_OPTION: &str = "@rimz_rename_target";

const SIZING_CLIENT: &str = "#{!=:#{L:#{?#{&&:#{==:#{client_session},#{session_name}},#{==:#{m:*ignore-size*,#{client_flags}},0}},1,}},}";
const WINDOW_GEOMETRY: &str = "#{window_id} #{window_active} #{window_width} #{window_height} #{window_stack_index} #{window-size}";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TmuxPaneGeometry {
    pub(super) pane_id: String,
    pub(super) window_id: String,
    pub(super) pane_width: u64,
    pub(super) window_width: u64,
    pub(super) is_sidebar: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TmuxPaneCell {
    pane_id: String,
    left: u64,
    width: u64,
    top: u64,
    height: u64,
}

struct NativePaneRect {
    rect: PaneRect,
    stack: String,
    zoomed: bool,
    floating: bool,
    chrome: bool,
}

fn companion_stack_target(panes: &[NativePaneRect]) -> Option<PaneId> {
    let work = panes
        .iter()
        .filter(|pane| !pane.floating && !pane.chrome)
        .collect::<Vec<_>>();
    let first = work.first()?;
    if panes.iter().any(|pane| !pane.floating && pane.zoomed)
        || (work.len() > 1
            && (first.stack.is_empty() || work.iter().any(|pane| pane.stack != first.stack)))
    {
        return None;
    }
    let top = work.iter().map(|pane| pane.rect.y).min()?;
    let bottom = work.iter().map(|pane| pane.rect.y + pane.rect.rows).max()?;
    let open_rows = (bottom - top).saturating_sub(2 * work.len() as u64 + 1);
    if open_rows < crate::mux::COMPANION_STACK_MIN_CONTENT_ROWS {
        return None;
    }
    work.into_iter()
        .max_by_key(|pane| pane.rect.y)
        .map(|pane| pane.rect.pane_id.clone())
}

pub(super) struct OpenedWindow {
    pub(super) window_id: String,
    pub(super) first_pane: String,
}

pub(super) struct SessionWindowLookup {
    pub(super) matching: Option<String>,
    pub(super) last: Option<String>,
}

pub(super) fn equal_split_size(pane_count: usize, split_index: usize) -> String {
    debug_assert!(pane_count >= 2 && (1..pane_count).contains(&split_index));
    let remaining = pane_count - split_index;
    format!("{}%", 100 * remaining / (remaining + 1))
}

pub(super) fn even_column_heights(total_height: u64, pane_count: usize) -> Vec<u64> {
    debug_assert!(pane_count > 0 && total_height >= pane_count as u64);
    let separators = pane_count.saturating_sub(1) as u64;
    let available = total_height.saturating_sub(separators);
    let pane_count = pane_count as u64;
    let base = available / pane_count;
    let remainder = available % pane_count;
    (0..pane_count)
        .map(|index| base + u64::from(index >= pane_count - remainder))
        .collect()
}

pub(super) fn even_split_sizes(total: u64, pane_count: usize) -> Vec<u64> {
    if pane_count < 2 {
        return Vec::new();
    }
    let cells = even_column_heights(total.max(pane_count as u64), pane_count);
    (1..pane_count)
        .map(|index| cells[index..].iter().sum::<u64>() + (pane_count - 1 - index) as u64)
        .collect()
}

#[derive(Clone, Copy)]
pub(super) enum SplitAxis {
    Columns,
    Rows,
}

impl SplitAxis {
    fn direction(self) -> &'static str {
        match self {
            Self::Columns => "-h",
            Self::Rows => "-v",
        }
    }

    fn extent_format(self) -> &'static str {
        match self {
            Self::Columns => "#{pane_width}",
            Self::Rows => "#{pane_height}",
        }
    }
}

pub(super) fn window_name_arg(raw: &str) -> String {
    format_literal(&tmux_window_name(raw))
}

impl TmuxBackend {
    pub(super) fn read_lagging_views(
        &self,
        session: &str,
    ) -> Result<Option<crate::mux::LaggingViews>> {
        let format = format!(
            "{WINDOW_GEOMETRY} {SIZING_CLIENT}|#{{P:#{{history_size}}:#{{alternate_on}}#,}}"
        );
        let output = self
            .cmd()
            .args(["list-windows", "-t", session, "-F", &format])
            .run()?;
        select_lagging_views(&String::from_utf8_lossy(&output.stdout))
    }

    pub(super) fn read_lagging_view(
        &self,
        session: &str,
        pane: &PaneId,
    ) -> Result<Option<crate::mux::LaggingView>> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        let format = format!("#{{session_id}} {WINDOW_GEOMETRY} {SIZING_CLIENT}");
        let output = self
            .batch_spec(&[session, pane.raw()].map(|target| {
                ["display-message", "-p", "-t", target, &format]
                    .map(str::to_owned)
                    .into()
            }))
            .run()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut lines = text.lines();
        let (source_session, current) = lines
            .next()
            .and_then(|line| line.split_once(' '))
            .ok_or_else(geometry_error)?;
        let (target_session, target) = lines
            .next()
            .and_then(|line| line.split_once(' '))
            .ok_or_else(geometry_error)?;
        if lines.next().is_some() {
            return Err(geometry_error());
        }
        if source_session != target_session {
            return Ok(None);
        }
        Ok(
            select_lagging_views(&format!("{current}\n{target}"))?.and_then(|lag| {
                lag.views
                    .into_iter()
                    .next()
                    .map(|view| crate::mux::LaggingView {
                        view,
                        target: lag.target,
                    })
            }),
        )
    }

    pub(super) fn fit_hidden_views(
        &self,
        views: &[crate::ids::ViewId],
        target: crate::mux::ViewSize,
        sidebar_cols: std::num::NonZeroU16,
    ) -> Result<Vec<crate::mux::ViewFit>> {
        let reads = views
            .iter()
            .map(|view| {
                let window = view.as_str();
                vec![
                    ["show-options", "-wqv", "-t", window, "window-size"]
                        .map(str::to_owned)
                        .into(),
                    [
                        "list-panes",
                        "-t",
                        window,
                        "-F",
                        "#{pane_id} #{==:#{pane_title},rimz-sidebar}",
                    ]
                    .map(str::to_owned)
                    .into(),
                ]
            })
            .collect::<Vec<_>>();
        let before = self.run_script(&reads)?;
        let fits = before
            .lines
            .iter()
            .zip(views)
            .map(|(line, view)| {
                if !line.completed {
                    return Vec::new();
                }
                match Self::fit_hidden_view(view, target, sidebar_cols, &line.stdout) {
                    Ok(command) => vec![command],
                    Err(err) => {
                        tracing::debug!(%view, error = %err, "hidden-view fit read failed");
                        Vec::new()
                    }
                }
            })
            .collect::<Vec<_>>();
        let output = self.run_script(&fits)?;
        Ok(output
            .lines
            .iter()
            .map(|line| {
                if !line.completed {
                    return crate::mux::ViewFit::Failed;
                }
                match parse_fitted_panes(&line.stdout) {
                    Ok(Some(panes)) => crate::mux::ViewFit::Fitted(panes),
                    Ok(None) => crate::mux::ViewFit::Skipped,
                    Err(_) => crate::mux::ViewFit::Failed,
                }
            })
            .collect())
    }

    fn fit_hidden_view(
        view: &crate::ids::ViewId,
        target: crate::mux::ViewSize,
        sidebar_cols: std::num::NonZeroU16,
        before: &str,
    ) -> Result<Vec<String>> {
        let window = view.as_str();
        window
            .strip_prefix('@')
            .and_then(|id| id.parse::<u32>().ok())
            .ok_or_else(geometry_error)?;
        let mut lines = before.lines().peekable();
        let local = match lines.peek().copied() {
            Some("latest" | "largest" | "smallest" | "manual") => lines.next().unwrap_or_default(),
            _ => "",
        };
        let mut sidebars = Vec::new();
        let mut panes = 0;
        for line in lines {
            let mut fields = line.split_whitespace();
            let pane = fields.next().ok_or_else(geometry_error)?;
            pane.strip_prefix('%')
                .and_then(|id| id.parse::<u32>().ok())
                .ok_or_else(geometry_error)?;
            match fields.next() {
                Some("1") => sidebars.push(pane),
                Some("0") => (),
                _ => return Err(geometry_error()),
            }
            if fields.next().is_some() {
                return Err(geometry_error());
            }
            panes += 1;
        }
        let sidebar_guard = "#{&&:#{==:#{window_zoomed_flag},0},#{&&:#{>:#{window_panes},1},#{==:#{P:#{?#{==:#{pane_title},rimz-sidebar},1,}},1}}}";
        let sidebar_resize = match sidebars.as_slice() {
            [pane] if panes > 1 => format!(
                "if-shell -F -t {window} '{sidebar_guard}' 'resize-pane -t {pane} -x {sidebar_cols} ; display-message -p -t {pane} \"sidebar {pane} #{{pane_width}}\"' ; "
            ),
            _ => String::new(),
        };
        let restore = match local {
            "" => format!("set-window-option -u -t {window} window-size"),
            option @ ("latest" | "largest" | "smallest" | "manual") => {
                format!("set-window-option -t {window} window-size {option}")
            }
            _ => return Err(geometry_error()),
        };
        let differs = format!(
            "#{{||:#{{!=:#{{window_width}},{}}},#{{!=:#{{window_height}},{}}}}}",
            target.cols, target.rows
        );
        let guard = format!(
            "#{{&&:#{{&&:#{{==:#{{window_active}},0}},#{{!=:#{{window-size}},manual}}}},#{{&&:{SIZING_CLIENT},{differs}}}}}"
        );
        let commands = format!(
            "resize-window -t {window} -x {} -y {} ; {sidebar_resize}{restore} ; list-panes -t {window} -F '#{{pane_id}} #{{pane_height}}'",
            target.cols, target.rows
        );
        Ok([
            "if-shell",
            "-F",
            "-t",
            window,
            &guard,
            &commands,
            "display-message -p skipped",
        ]
        .map(str::to_owned)
        .into())
    }

    fn pane_rectangles(
        &self,
        anchor: &PaneId,
        timeout: std::time::Duration,
    ) -> Result<Option<Vec<NativePaneRect>>> {
        ensure_pane_backend(anchor, MuxName::Tmux)?;
        let output = match self.cmd().args([
            "list-panes", "-t", anchor.raw(), "-F",
            "#{pane_id} #{pane_left} #{pane_width} #{pane_top} #{pane_height}|#{window_zoomed_flag}|#{pane_floating_flag}|#{==:#{pane_title},rimz-sidebar}|#{pane_current_command}|#{@rimz_stack}|#{pane_start_command}",
        ]).run_with_timeout(timeout) {
            Ok(output) => output,
            Err(MuxErr::Command { stderr, .. }) if stderr.contains("can't find pane") => return Ok(None),
            Err(err) => return Err(err),
        };
        let mut panes = Vec::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let fields = line.splitn(7, '|').collect::<Vec<_>>();
            let [cell, zoomed, floating, sidebar, command, stack, spawn] = fields.as_slice() else {
                return Ok(None);
            };
            let Some(cell) = parse_tmux_pane_cell(cell) else {
                return Ok(None);
            };
            if cell
                .pane_id
                .strip_prefix('%')
                .and_then(|id| id.parse::<u64>().ok())
                .is_none()
                || cell.width == 0
                || cell.height == 0
                || cell.left.checked_add(cell.width).is_none()
                || cell.top.checked_add(cell.height).is_none()
            {
                return Ok(None);
            }
            let pane = PaneRect {
                pane_id: PaneId::from_parts(MuxName::Tmux, cell.pane_id),
                x: cell.left,
                y: cell.top,
                cols: cell.width,
                rows: cell.height,
            };
            panes.push(NativePaneRect {
                rect: pane,
                stack: (*stack).to_owned(),
                zoomed: *zoomed == "1",
                floating: *floating == "1",
                chrome: *sidebar == "1"
                    || crate::pane::command_is_sidebar_chrome(command)
                    || spawn_command_is_sidebar_serve(spawn),
            });
        }
        Ok(Some(panes))
    }

    pub(super) fn companion_append_target(&self, anchor: &PaneId) -> Result<Option<PaneId>> {
        let Some(listed) = self.pane_rectangles(anchor, std::time::Duration::from_secs(2))? else {
            return Ok(None);
        };
        Ok(companion_stack_target(&listed))
    }

    pub(super) fn set_pane_rimz_title(&self, pane_id: &str, name: &crate::pane::PaneTitle) {
        if let Err(err) = self.set_pane_rimz_title_command(pane_id, name).run() {
            tracing::warn!(
                pane = pane_id,
                title = %name,
                tags.operation = "tmux.set_pane_title",
                error = &err as &dyn std::error::Error,
                "could not set the pane's RimZ title; using its process fallback",
            );
        }
    }

    fn set_pane_rimz_title_command(
        &self,
        pane_id: &str,
        name: &crate::pane::PaneTitle,
    ) -> CommandSpec {
        let mut command = self.cmd().args([
            "set-option".to_owned(),
            "-p".to_owned(),
            "-t".to_owned(),
            pane_id.to_owned(),
            RIMZ_TITLE_OPTION.to_owned(),
            name.as_str().to_owned(),
        ]);
        if let Some((origin, lead, rest)) = name.lead() {
            let origin = match origin {
                crate::pane::PaneTitleOrigin::Team => "team",
                crate::pane::PaneTitleOrigin::Automation => "automation",
            };
            for (option, value) in [
                (RIMZ_ORIGIN_OPTION, origin),
                (RIMZ_TITLE_LEAD_OPTION, lead),
                (RIMZ_TITLE_REST_OPTION, rest),
            ] {
                command = command.args([";", "set-option", "-p", "-t", pane_id, option, value]);
            }
        } else {
            for option in [
                RIMZ_ORIGIN_OPTION,
                RIMZ_TITLE_LEAD_OPTION,
                RIMZ_TITLE_REST_OPTION,
            ] {
                command = command.args([";", "set-option", "-pu", "-t", pane_id, option]);
            }
        }
        command
    }

    pub(super) fn claim_window_command(
        &self,
        anchor: &PaneId,
        name: &str,
        pane_name: &crate::pane::PaneTitle,
    ) -> Result<CommandSpec> {
        let rename = Self::rename_window_args(anchor, name)?;
        Ok(self
            .set_pane_rimz_title_command(anchor.raw(), pane_name)
            .arg(";")
            .args(rename)
            .arg(";")
            .args(Self::window_owner_args(
                anchor.raw(),
                name,
                &[anchor.raw().to_owned()],
            )))
    }

    pub(super) fn window_owner_args(target: &str, base: &str, founders: &[String]) -> Vec<String> {
        [
            "set-option",
            "-w",
            "-t",
            target,
            RIMZ_TAB_BASE_OPTION,
            &tmux_window_name(base),
            ";",
            "set-option",
            "-w",
            "-t",
            target,
            RIMZ_TAB_FOUNDERS_OPTION,
            &founders.join(" "),
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect()
    }

    pub(super) fn release_window_command(
        &self,
        anchor: &PaneId,
        name: &str,
    ) -> Result<CommandSpec> {
        let mut command = self.rename_window_command(anchor, name)?;
        for option in [
            "automatic-rename",
            RIMZ_TAB_BASE_OPTION,
            RIMZ_TAB_FOUNDERS_OPTION,
        ] {
            command = command.args([";", "set-option", "-wu", "-t", anchor.raw(), option]);
        }
        for option in [
            RIMZ_TITLE_OPTION,
            RIMZ_ORIGIN_OPTION,
            RIMZ_TITLE_LEAD_OPTION,
            RIMZ_TITLE_REST_OPTION,
        ] {
            command = command.args([";", "set-option", "-wU", "-t", anchor.raw(), option]);
        }
        Ok(command)
    }

    fn rename_window_args(anchor: &PaneId, name: &str) -> Result<Vec<String>> {
        ensure_pane_backend(anchor, MuxName::Tmux)?;
        Ok(vec![
            "rename-window".to_owned(),
            "-t".to_owned(),
            anchor.raw().to_owned(),
            window_name_arg(name),
        ])
    }

    pub(super) fn rename_window_command(&self, anchor: &PaneId, name: &str) -> Result<CommandSpec> {
        Ok(self.cmd().args(Self::rename_window_args(anchor, name)?))
    }

    pub(super) fn rebuild_window_command(
        &self,
        anchor: &PaneId,
        name: &str,
        base: &str,
    ) -> Result<CommandSpec> {
        Ok(self.rename_window_command(anchor, name)?.args([
            ";",
            "set-option",
            "-w",
            "-t",
            anchor.raw(),
            RIMZ_TAB_BASE_OPTION,
            base,
        ]))
    }

    pub(super) fn window_name_guarded_command(
        &self,
        anchor: &PaneId,
        observed: &str,
        name: &str,
        command: &CommandSpec,
    ) -> Result<CommandSpec> {
        let prefix = self.cmd().args.len();
        let segments: Vec<Vec<String>> = command.args[prefix..]
            .split(|word| word == ";")
            .map(|words| {
                let rename = words.first().is_some_and(|verb| verb == "rename-window");
                words
                    .iter()
                    .enumerate()
                    .map(|(index, word)| {
                        if rename && index + 1 == words.len() {
                            format!("#{{{RENAME_TARGET_OPTION}}}")
                        } else {
                            word.clone()
                        }
                    })
                    .collect()
            })
            .collect();
        let target = anchor.raw();
        let condition = format!("#{{==:#{{window_name}},#{{{RENAME_OBSERVED_OPTION}}}}}");
        let target_name = tmux_window_name(name);
        let guarded = join_commands(&segments);
        Ok(self.cmd().args([
            "set-option",
            "-w",
            "-t",
            target,
            RENAME_OBSERVED_OPTION,
            observed,
            ";",
            "set-option",
            "-w",
            "-t",
            target,
            RENAME_TARGET_OPTION,
            target_name.as_str(),
            ";",
            "if-shell",
            "-F",
            "-t",
            target,
            condition.as_str(),
            guarded.as_str(),
            ";",
            "set-option",
            "-wu",
            "-t",
            target,
            RENAME_OBSERVED_OPTION,
            ";",
            "set-option",
            "-wu",
            "-t",
            target,
            RENAME_TARGET_OPTION,
        ]))
    }

    pub(super) fn open_named_window(
        &self,
        session: &str,
        name: &str,
        cwd: &Path,
        argv: &[String],
        after: Option<&PaneId>,
        env: &BTreeMap<String, String>,
    ) -> Result<OpenedWindow> {
        let anchor_window = match after
            .map(|anchor| self.window_id_for_pane(anchor, session))
            .transpose()
        {
            Ok(window) => window,
            Err(err) => {
                tracing::warn!(
                    tags.operation = "tmux.place_tab",
                    error = &err as &dyn std::error::Error,
                    "could not place the new window after its anchor; appending it instead",
                );
                None
            }
        };
        self.open_named_window_after(session, name, cwd, argv, anchor_window.as_deref(), env)
    }

    pub(super) fn open_named_window_after(
        &self,
        session: &str,
        name: &str,
        cwd: &Path,
        argv: &[String],
        anchor_window: Option<&str>,
        env: &BTreeMap<String, String>,
    ) -> Result<OpenedWindow> {
        let birth_name = format!("rimz-birth-{}", uuid::Uuid::now_v7().simple());
        let birth_target = format!("={session}:={birth_name}");
        let mut args = vec!["new-window".to_owned(), "-d".to_owned()];
        if anchor_window.is_some() {
            args.push("-a".to_owned());
        }
        args.extend([
            "-P".to_owned(),
            "-F".to_owned(),
            "#{window_id} #{pane_id}".to_owned(),
            "-t".to_owned(),
            anchor_window.unwrap_or(session).to_owned(),
            "-n".to_owned(),
            birth_name,
            "-c".to_owned(),
            format_literal(&cwd.to_string_lossy()),
        ]);
        for (key, value) in env {
            args.extend(["-e".to_owned(), format!("{key}={value}")]);
        }
        let output = self
            .cmd()
            .args(args)
            .args(argv.iter().cloned())
            .args([
                ";",
                "set-option",
                "-w",
                "-t",
                &birth_target,
                RIMZ_TAB_BASE_OPTION,
                &tmux_window_name(name),
                ";",
                "set-option",
                "-w",
                "-F",
                "-t",
                &birth_target,
                RIMZ_TAB_FOUNDERS_OPTION,
                "#{pane_id}",
                ";",
                "rename-window",
                "-t",
                &birth_target,
                &window_name_arg(name),
            ])
            .run()?;
        let (window_id, first_pane) = parse_new_window_ids(&output.stdout)?;
        Ok(OpenedWindow {
            window_id,
            first_pane,
        })
    }

    fn window_id_for_pane(&self, pane: &PaneId, session: &str) -> Result<String> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        let output = self
            .cmd()
            .args([
                "display-message",
                "-p",
                "-t",
                pane.raw(),
                "#{session_name} #{window_id}",
            ])
            .run()?;
        let raw = String::from_utf8_lossy(&output.stdout);
        if let Some((anchor_session, window_id)) = raw.trim_end().rsplit_once(' ')
            && anchor_session == session
            && window_id.starts_with('@')
        {
            return Ok(window_id.to_owned());
        }
        Err(output_error(format!(
            "pane `{pane}` did not resolve to a window in session `{session}`"
        )))
    }

    pub(super) fn kill_pane(&self, pane: &PaneId) -> Result<()> {
        ensure_pane_backend(pane, MuxName::Tmux)?;
        self.cmd()
            .args([
                "kill-pane".to_owned(),
                "-t".to_owned(),
                pane.raw().to_owned(),
            ])
            .run()
            .map(|_| ())
    }

    pub(super) fn add_sidebar_to_window(
        &self,
        opts: &SidebarPaneOptions,
        window_id: &str,
    ) -> Result<PaneId> {
        let view_cols = self
            .window_width(window_id)
            .map(|cols| u16::try_from(cols).unwrap_or(u16::MAX));
        let size = opts.target.cols(view_cols).to_string();
        let mut args = vec![
            "split-window".to_owned(),
            "-d".to_owned(),
            "-h".to_owned(),
            "-c".to_owned(),
            "#{session_path}".to_owned(),
            "-P".to_owned(),
            "-F".to_owned(),
            "#{pane_id}".to_owned(),
        ];
        if let Some(pane) = self.leftmost_full_height_pane(window_id) {
            args.extend([
                "-b".to_owned(),
                "-l".to_owned(),
                size,
                "-t".to_owned(),
                pane,
            ]);
        } else {
            args.extend([
                "-f".to_owned(),
                "-b".to_owned(),
                "-l".to_owned(),
                size,
                "-t".to_owned(),
                window_id.to_owned(),
            ]);
        }
        let output = self
            .cmd()
            .args(args)
            .args(sidebar_serve_argv(MuxName::Tmux, opts))
            .run()?;
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !raw.starts_with('%') {
            return Err(output_error(format!(
                "split-window returned invalid sidebar pane id `{raw}`"
            )));
        }
        Ok(PaneId::from_parts(MuxName::Tmux, raw))
    }

    pub(super) fn window_width(&self, window_id: &str) -> Option<u64> {
        let output = self
            .cmd()
            .args(["display-message", "-p", "-t", window_id, "#{window_width}"])
            .run()
            .ok()?;
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }

    fn window_width_and_status(&self, window_id: &str) -> Option<(u64, u16)> {
        let output = self
            .cmd()
            .args([
                "display-message",
                "-p",
                "-t",
                window_id,
                "#{window_width}|#{status}",
            ])
            .run()
            .ok()?;
        parse_window_width_and_status(&String::from_utf8_lossy(&output.stdout))
    }

    pub(super) fn normalize_detached_geometry(&self, session: &str, cols: u16, rows: u16) {
        let output = match self
            .batch_spec(&[
                vec![
                    "display-message".into(),
                    "-p".into(),
                    "-t".into(),
                    session.into(),
                    concat!(
                        "#{default-size}|#{status}|#{window_id}|",
                        "#{window_width}|#{window_height}|#{window-size}",
                    )
                    .into(),
                ],
                vec![
                    "show-options".into(),
                    "-wqv".into(),
                    "-t".into(),
                    session.into(),
                    "window-size".into(),
                ],
            ])
            .run()
        {
            Ok(output) => output,
            Err(err) => {
                tracing::warn!(
                    session,
                    tags.operation = "tmux.reconcile.read_geometry",
                    error = &err as &dyn std::error::Error,
                    "sidebar reconcile: reading detached geometry for normalization failed",
                );
                return;
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let Some(geometry) = parse_detached_geometry(&stdout) else {
            tracing::warn!(
                session,
                tags.operation = "tmux.reconcile.read_geometry",
                error = "invalid detached geometry",
                "sidebar reconcile: reading detached geometry for normalization failed",
            );
            return;
        };
        let default_size = format!("{cols}x{rows}");
        let mut commands = Vec::new();
        if geometry.default_size != default_size {
            commands.push(vec![
                "set-option".into(),
                "-t".into(),
                session.into(),
                "default-size".into(),
                default_size,
            ]);
        }
        let window_rows = rows.saturating_sub(geometry.status_lines).max(1);
        if geometry.policy != "manual" && geometry.size != (cols, window_rows) {
            commands.push(vec![
                "resize-window".into(),
                "-t".into(),
                geometry.window.into(),
                "-x".into(),
                cols.to_string(),
                "-y".into(),
                window_rows.to_string(),
            ]);
            commands.push(window_option_argv(
                "window-size",
                geometry.local_policy,
                Some(geometry.window),
            ));
        }
        if let Err(err) = self.batch(&commands) {
            tracing::warn!(
                session,
                cols,
                rows,
                tags.operation = "tmux.reconcile.normalize_geometry",
                error = &err as &dyn std::error::Error,
                "sidebar reconcile: detached geometry normalization failed; continuing best-effort",
            );
        }
    }

    pub(super) fn session_pane_geometries(&self, session: &str) -> Result<Vec<TmuxPaneGeometry>> {
        let output = self.session_pane_geometries_command(session).run()?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(parse_tmux_pane_geometry)
            .collect())
    }

    pub(super) fn session_pane_geometries_command(&self, session: &str) -> CommandSpec {
        self.cmd().args([
            "list-panes",
            "-s",
            "-t",
            session,
            "-F",
            "#{pane_id} #{window_id} #{pane_width} #{window_width} #{==:#{pane_title},rimz-sidebar}",
        ])
    }

    pub(super) fn normalize_tab_birth_width(
        &self,
        window_id: &str,
        first_pane: &str,
        sidebar: &SidebarPaneOptions,
    ) -> bool {
        let Some((full_w, full_h)) = self.widest_client_size(&sidebar.session_name) else {
            return false;
        };
        let status_lines = match self.window_width_and_status(window_id) {
            Some((width, _)) if width >= full_w => return false,
            Some((_, status_lines)) => u64::from(status_lines),
            None => 0,
        };
        let target_h = full_h.saturating_sub(status_lines).max(1);
        if self
            .cmd()
            .args([
                "resize-window".to_owned(),
                "-t".to_owned(),
                window_id.to_owned(),
                "-x".to_owned(),
                full_w.to_string(),
                "-y".to_owned(),
                target_h.to_string(),
            ])
            .run()
            .is_err()
        {
            return false;
        }

        if let Some(sidebar_pane) = self.leftmost_pane(window_id)
            && sidebar_pane != first_pane
        {
            let sidebar_cols = sidebar
                .target
                .cols(Some(u16::try_from(full_w).unwrap_or(u16::MAX)))
                .get();
            let _ = self
                .cmd()
                .args([
                    "resize-pane".to_owned(),
                    "-t".to_owned(),
                    sidebar_pane,
                    "-x".to_owned(),
                    sidebar_cols.to_string(),
                ])
                .run();
        }
        true
    }

    pub(super) fn restore_window_autosize(&self, window_id: &str) {
        let _ = self
            .cmd()
            .args([
                "set-window-option".to_owned(),
                "-u".to_owned(),
                "-t".to_owned(),
                window_id.to_owned(),
                "window-size".to_owned(),
            ])
            .run();
    }

    pub(super) fn widest_client_size(&self, session: &str) -> Option<(u64, u64)> {
        let output = self
            .cmd()
            .args([
                "list-clients",
                "-t",
                session,
                "-F",
                "#{client_width} #{client_height} #{client_flags}",
            ])
            .run()
            .ok()?;
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let width: u64 = fields.next()?.parse().ok()?;
                let height: u64 = fields.next()?.parse().ok()?;
                let flags = fields.next().unwrap_or("");
                (!flags.split(',').any(|flag| flag == "ignore-size")).then_some((width, height))
            })
            .max_by_key(|(width, _)| *width)
    }

    pub(super) fn popup_area(&self, client: &str) -> Option<PopupArea> {
        let output = self
            .cmd()
            .args([
                "list-clients",
                "-F",
                "#{client_name} #{client_width} #{client_height} #{window_width} #{window_height}",
            ])
            .run_with_timeout(crate::mux::popup::AREA_READ_TIMEOUT)
            .ok()?;
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| {
                let mut fields = line.rsplitn(5, ' ');
                let mut size = || fields.next()?.parse::<u16>().ok().filter(|size| *size > 0);
                let (rows, cols, client_rows, client_cols) = (size()?, size()?, size()?, size()?);
                (fields.next()? == client).then(|| PopupArea {
                    cols: cols.min(client_cols),
                    rows: rows.min(client_rows),
                })
            })
    }

    fn leftmost_pane(&self, window_id: &str) -> Option<String> {
        let output = self
            .cmd()
            .args([
                "list-panes",
                "-t",
                window_id,
                "-F",
                "#{pane_at_left} #{pane_id}",
            ])
            .run()
            .ok()?;
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("1 ").map(|id| id.trim().to_owned()))
    }

    fn leftmost_full_height_pane(&self, window_id: &str) -> Option<String> {
        let output = self
            .cmd()
            .args([
                "list-panes",
                "-t",
                window_id,
                "-F",
                "#{pane_at_left} #{pane_at_top} #{pane_at_bottom} #{pane_id}",
            ])
            .run()
            .ok()?;
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| {
                let mut fields = line.split_whitespace();
                let at_left = fields.next()?;
                let at_top = fields.next()?;
                let at_bottom = fields.next()?;
                let id = fields.next()?;
                (at_left == "1" && at_top == "1" && at_bottom == "1").then(|| id.to_owned())
            })
    }

    pub(super) fn session_window_lookup(
        &self,
        session: &str,
        name: &str,
    ) -> Result<SessionWindowLookup> {
        let sanitized = tmux_window_name(name);
        let config = crate::config::MachineConfig::load_lenient();
        let output = self
            .cmd()
            .args([
                "list-windows",
                "-t",
                session,
                "-F",
                "#{window_id}\t#{window_index}\t#{window_name}",
            ])
            .run()?;
        Ok(parse_session_window_lookup(
            &String::from_utf8_lossy(&output.stdout),
            name,
            &sanitized,
            &config.theme,
        ))
    }

    fn owned_window_names(&self, session: &str) -> Result<Vec<String>> {
        let format = format!("#{{!=:#{{{RIMZ_TAB_BASE_OPTION}}},}}\t#{{window_name}}");
        let output = self
            .cmd()
            .args(["list-windows", "-t", session, "-F", &format])
            .run()?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let (owned, name) = line.split_once('\t')?;
                (owned.trim() == "1").then(|| name.trim().to_owned())
            })
            .collect())
    }

    pub(super) fn lead_window(&self, session: &str, name: &str) {
        let name = tmux_window_name(name);
        let base = self.base_index();
        let active_window = match self
            .cmd()
            .args(["display-message", "-p", "-t", session, "#{window_id}"])
            .run()
        {
            Ok(output) => {
                let window_id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                (!window_id.is_empty()).then_some(window_id)
            }
            Err(err) => {
                tracing::warn!(
                    session = %session,
                    tags.operation = "tmux.capture_active_window",
                    error = &err as &dyn std::error::Error,
                    "could not capture the active window before moving the daemon window",
                );
                None
            }
        };
        if let Err(err) = self.batch(&swap_window_commands(session, &name, &base)) {
            tracing::warn!(
                session = %session,
                tags.operation = "tmux.move_daemon_window",
                error = &err as &dyn std::error::Error,
                "could not move the daemon window to the front",
            );
            return;
        }
        let Some(active_window) = active_window else {
            return;
        };
        if let Err(err) = self
            .cmd()
            .args(["select-window".to_owned(), "-t".to_owned(), active_window])
            .run()
        {
            tracing::warn!(
                session = %session,
                tags.operation = "tmux.restore_active_window",
                error = &err as &dyn std::error::Error,
                "could not restore focus after moving the daemon window",
            );
        }
    }

    pub(super) fn seed_resume_windows(&self, opts: &SidebarPaneOptions) {
        if opts.resume_tabs.is_empty() {
            return;
        }
        let existing = match self.owned_window_names(&opts.session_name) {
            Ok(names) => names,
            Err(err) => {
                tracing::warn!(
                    session = %opts.session_name,
                    tags.operation = "tmux.resume.window_probe",
                    error = &err as &dyn std::error::Error,
                    "resume: window probe failed; leaving the agents out",
                );
                return;
            }
        };
        let config = crate::config::MachineConfig::load_lenient();
        let theme = &config.theme;
        let mut existing_counts: BTreeMap<String, usize> = BTreeMap::new();
        for name in &existing {
            let stripped = crate::theme::strip_status_glyph_suffix(name, theme);
            *existing_counts.entry(stripped.to_owned()).or_insert(0) += 1;
        }
        let mut focus_window: Option<String> = None;
        for tab in &opts.resume_tabs {
            let Some(first) = tab
                .layout
                .columns
                .first()
                .and_then(|column| column.panes.first())
            else {
                continue;
            };
            let label = tmux_window_name(&tab.label);
            if let Some(remaining) = existing_counts.get_mut(&label)
                && *remaining > 0
            {
                *remaining -= 1;
                continue;
            }
            match self.open_named_window(
                &opts.session_name,
                &tab.label,
                &tab.cwd,
                &first.argv,
                None,
                &tab.env,
            ) {
                Ok(opened) => {
                    if let Some(name) = first.name.as_ref() {
                        self.set_pane_rimz_title(&opened.first_pane, name);
                    }
                    if focus_window.is_none() {
                        focus_window = Some(opened.window_id.clone());
                    }
                    if let Err(err) = self
                        .split_layout_columns(&opened.first_pane, &tab.cwd, &tab.layout, &tab.env)
                        .and_then(|founders| {
                            self.cmd()
                                .args(Self::window_owner_args(
                                    &opened.window_id,
                                    &tab.label,
                                    &founders,
                                ))
                                .run()
                        })
                    {
                        tracing::warn!(
                            session = %opts.session_name,
                            tab = %tab.label,
                            tags.operation = "tmux.resume.split_window",
                            error = &err as &dyn std::error::Error,
                            "resume: launching or recording agent panes failed; leaving them out",
                        );
                    }
                }
                Err(err) => tracing::warn!(
                    session = %opts.session_name,
                    tab = %tab.label,
                    tags.operation = "tmux.resume.launch_window",
                    error = &err as &dyn std::error::Error,
                    "resume: launching the resume window failed or returned invalid ids; leaving extra panes out",
                ),
            }
        }
        if let Some(window_id) = focus_window {
            let _ = self
                .cmd()
                .args(["select-window".to_owned(), "-t".to_owned(), window_id])
                .run();
        }
    }

    fn split_named_printed(
        &self,
        direction: &str,
        target: &str,
        size: Option<&str>,
        cwd: &Path,
        pane: &crate::mux::PaneCmd,
        env: &BTreeMap<String, String>,
    ) -> Result<String> {
        let pane_id = self.split_printed_with_reason(
            direction,
            target,
            size,
            cwd,
            &pane.argv,
            "split-window did not print a pane id",
            env,
        )?;
        if let Some(name) = &pane.name {
            self.set_pane_rimz_title(&pane_id, name);
        }
        Ok(pane_id)
    }

    pub(super) fn split_even_run(
        &self,
        axis: SplitAxis,
        anchor: &str,
        cwd: &Path,
        panes: &[&crate::mux::PaneCmd],
        env: &BTreeMap<String, String>,
    ) -> Result<Vec<String>> {
        if panes.is_empty() {
            return Ok(Vec::new());
        }
        let sizes = even_split_sizes(self.pane_extent(axis, anchor)?, panes.len() + 1);
        let mut created = Vec::with_capacity(panes.len());
        let mut previous = anchor.to_owned();
        for (pane, size) in panes.iter().zip(sizes) {
            previous = self.split_named_printed(
                axis.direction(),
                &previous,
                Some(&size.to_string()),
                cwd,
                pane,
                env,
            )?;
            created.push(previous.clone());
        }
        Ok(created)
    }

    fn pane_extent(&self, axis: SplitAxis, pane: &str) -> Result<u64> {
        let output = self
            .cmd()
            .args(["display-message", "-p", "-t", pane, axis.extent_format()])
            .run()?;
        let raw = String::from_utf8_lossy(&output.stdout);
        raw.trim().parse().map_err(|_| {
            output_error(format!(
                "display-message returned an invalid pane extent `{}`",
                raw.trim()
            ))
        })
    }

    pub(super) fn append_equal_host_columns<'a>(
        &self,
        first_pane: &str,
        pane_count: usize,
        columns: impl IntoIterator<Item = &'a HostPane>,
        empty_reason: &str,
    ) -> Result<()> {
        let mut previous = first_pane.to_owned();
        for (index, pane) in columns.into_iter().enumerate() {
            let size = equal_split_size(pane_count, index + 1);
            previous = self.split_printed_with_reason(
                "-h",
                &previous,
                Some(&size),
                &pane.cwd,
                &pane.argv,
                empty_reason,
                &BTreeMap::new(),
            )?;
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared split options plus the caller's diagnostic and pane environment"
    )]
    fn split_printed_with_reason(
        &self,
        direction: &str,
        target: &str,
        size: Option<&str>,
        cwd: &Path,
        argv: &[String],
        empty_reason: &str,
        env: &BTreeMap<String, String>,
    ) -> Result<String> {
        let mut args = vec![
            "split-window".to_owned(),
            "-d".to_owned(),
            direction.to_owned(),
            "-P".to_owned(),
            "-F".to_owned(),
            "#{pane_id}".to_owned(),
            "-t".to_owned(),
            target.to_owned(),
        ];
        if let Some(size) = size {
            args.extend(["-l".to_owned(), size.to_owned()]);
        }
        args.extend(["-c".to_owned(), format_literal(&cwd.to_string_lossy())]);
        for (key, value) in env {
            args.extend(["-e".to_owned(), format!("{key}={value}")]);
        }
        let output = self.cmd().args(args).args(argv.iter().cloned()).run()?;
        let pane_id = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if pane_id.is_empty() {
            return Err(output_error(empty_reason));
        }
        Ok(pane_id)
    }
}

fn parse_session_window_lookup(
    output: &str,
    name: &str,
    sanitized: &str,
    theme: &crate::config::ThemeConfig,
) -> SessionWindowLookup {
    let mut matching = None;
    let mut last: Option<(u64, String)> = None;
    for line in output.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(id), Some(index), Some(window)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let Ok(index) = index.trim().parse::<u64>()
            && last.as_ref().is_none_or(|(best, _)| index >= *best)
        {
            last = Some((index, id.to_owned()));
        }
        if matching.is_none() {
            let window = crate::theme::strip_status_glyph_suffix(window.trim(), theme);
            if window == name || window == sanitized {
                matching = Some(id.to_owned());
            }
        }
    }
    SessionWindowLookup {
        matching,
        last: last.map(|(_, id)| id),
    }
}

pub(super) fn parse_tmux_pane_geometry(line: &str) -> Option<TmuxPaneGeometry> {
    let mut fields = line.split_whitespace();
    let geometry = TmuxPaneGeometry {
        pane_id: fields.next()?.to_owned(),
        window_id: fields.next()?.to_owned(),
        pane_width: fields.next()?.parse().ok()?,
        window_width: fields.next()?.parse().ok()?,
        is_sidebar: fields.next()? == "1",
    };
    fields.next().is_none().then_some(geometry)
}

fn parse_tmux_pane_cell(line: &str) -> Option<TmuxPaneCell> {
    let mut fields = line.split_whitespace();
    let cell = TmuxPaneCell {
        pane_id: fields.next()?.to_owned(),
        left: fields.next()?.parse().ok()?,
        width: fields.next()?.parse().ok()?,
        top: fields.next()?.parse().ok()?,
        height: fields.next()?.parse().ok()?,
    };
    fields.next().is_none().then_some(cell)
}

struct WindowGeometry {
    view: crate::ids::ViewId,
    current: bool,
    size: crate::mux::ViewSize,
    stack: usize,
    manual: bool,
    attached: bool,
    reflow_lines: u64,
}

fn geometry_error() -> MuxErr {
    output_error("invalid hidden-window geometry")
}

struct DetachedGeometry<'a> {
    default_size: &'a str,
    status_lines: u16,
    window: &'a str,
    size: (u16, u16),
    policy: &'a str,
    local_policy: Option<&'a str>,
}

fn status_line_count(status: &str) -> Option<u16> {
    match status {
        "off" => Some(0),
        "on" => Some(1),
        value => value.parse().ok().filter(|lines| (2..=5).contains(lines)),
    }
}

fn parse_window_width_and_status(output: &str) -> Option<(u64, u16)> {
    let (width, status) = output.trim().split_once('|')?;
    Some((width.parse().ok()?, status_line_count(status).unwrap_or(0)))
}

fn parse_detached_geometry(output: &str) -> Option<DetachedGeometry<'_>> {
    let mut lines = output.lines();
    let fields: Vec<_> = lines.next()?.split('|').collect();
    let [default_size, status, window, cols, rows, policy] = fields.as_slice() else {
        return None;
    };
    let status_lines = status_line_count(status)?;
    window.strip_prefix('@')?.parse::<u32>().ok()?;
    Some(DetachedGeometry {
        default_size,
        status_lines,
        window,
        size: (cols.parse().ok()?, rows.parse().ok()?),
        policy,
        local_policy: lines.next().filter(|policy| !policy.is_empty()),
    })
}

fn parse_window_geometry(line: &str) -> Option<WindowGeometry> {
    let (line, reflow_lines) = match line.split_once('|') {
        None => (line, 0),
        Some((line, history)) => {
            let lines = history
                .strip_suffix(',')?
                .split(',')
                .try_fold(0_u64, |total, pane| {
                    let (lines, alternate) = pane.split_once(':')?;
                    let lines = lines.parse::<u64>().ok()?;
                    match alternate {
                        "0" => total.checked_add(lines),
                        "1" => Some(total),
                        _ => None,
                    }
                })?;
            (line, lines)
        }
    };
    let mut fields = line.split_whitespace();
    let view = fields.next()?;
    view.strip_prefix('@')?.parse::<u32>().ok()?;
    let current = match fields.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let cols = fields.next()?.parse().ok().filter(|cols| *cols > 0)?;
    let rows = fields.next()?.parse().ok().filter(|rows| *rows > 0)?;
    let stack = fields.next()?.parse().ok()?;
    let manual = match fields.next()? {
        "manual" => true,
        "latest" | "largest" | "smallest" => false,
        _ => return None,
    };
    let attached = match fields.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    fields.next().is_none().then(|| WindowGeometry {
        view: crate::ids::ViewId::new_unchecked(view),
        current,
        size: crate::mux::ViewSize { cols, rows },
        stack,
        manual,
        attached,
        reflow_lines,
    })
}

fn parse_fitted_panes(
    output: &str,
) -> Result<Option<std::collections::HashMap<PaneId, crate::mux::FittedPane>>> {
    if output.trim() == "skipped" {
        return Ok(None);
    }
    let mut panes = std::collections::HashMap::new();
    let mut sidebar = None;
    for line in output.lines() {
        let reasserted = line.strip_prefix("sidebar ");
        let mut fields = reasserted.unwrap_or(line).split_whitespace();
        let pane = fields.next().ok_or_else(geometry_error)?;
        pane.strip_prefix('%')
            .and_then(|id| id.parse::<u32>().ok())
            .ok_or_else(geometry_error)?;
        let extent = fields
            .next()
            .and_then(|extent| extent.parse().ok())
            .filter(|extent| *extent > 0)
            .ok_or_else(geometry_error)?;
        if fields.next().is_some() {
            return Err(geometry_error());
        }
        let pane = PaneId::from_parts(MuxName::Tmux, pane);
        if reasserted.is_some() {
            if sidebar.replace((pane, extent)).is_some() || !panes.is_empty() {
                return Err(geometry_error());
            }
            continue;
        }
        panes.insert(
            pane,
            crate::mux::FittedPane {
                rows: extent,
                cols: None,
            },
        );
    }
    if panes.is_empty() {
        return Err(geometry_error());
    }
    if let Some((pane, cols)) = sidebar {
        panes.get_mut(&pane).ok_or_else(geometry_error)?.cols = Some(cols);
    }
    Ok(Some(panes))
}

fn select_lagging_views(output: &str) -> Result<Option<crate::mux::LaggingViews>> {
    let windows = output
        .lines()
        .map(|line| parse_window_geometry(line).ok_or_else(geometry_error))
        .collect::<Result<Vec<_>>>()?;
    let current = windows
        .iter()
        .find(|window| window.current)
        .ok_or_else(geometry_error)?;
    if !current.attached {
        return Ok(None);
    }
    let target = current.size;
    let mut hidden: Vec<_> = windows
        .into_iter()
        .filter(|window| !window.current && !window.manual && window.size != target)
        .collect();
    hidden.sort_by_key(|window| {
        if window.stack == 0 {
            usize::MAX
        } else {
            window.stack
        }
    });
    Ok(Some(crate::mux::LaggingViews {
        target,
        reflow_lines: hidden
            .iter()
            .map(|window| (window.view.clone(), window.reflow_lines))
            .collect(),
        views: hidden.into_iter().map(|window| window.view).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ViewId;
    use crate::mux::{LaggingViews, ViewSize};

    fn companion_member(id: &str, y: u64, rows: u64, stack: &str) -> NativePaneRect {
        NativePaneRect {
            rect: PaneRect {
                pane_id: PaneId::from_parts(MuxName::Tmux, id),
                x: 31,
                y,
                cols: 100,
                rows,
            },
            stack: stack.to_owned(),
            zoomed: false,
            floating: false,
            chrome: false,
        }
    }

    #[test]
    fn companion_stack_admits_lone_pane_and_targets_bottom_member() {
        let lone = companion_member("%1", 0, 13, "");
        assert_eq!(
            companion_stack_target(&[lone]),
            Some(PaneId::from_parts(MuxName::Tmux, "%1"))
        );
        let stack = [
            companion_member("%3", 14, 1, "%1"),
            companion_member("%1", 0, 13, "%1"),
        ];
        assert_eq!(
            companion_stack_target(&stack),
            Some(PaneId::from_parts(MuxName::Tmux, "%3"))
        );
    }

    #[test]
    fn companion_stack_room_admits_floor_but_not_one_row_less() {
        for (span, admits) in [(15, true), (14, false)] {
            let panes = [
                companion_member("%1", 0, span - 2, "%1"),
                companion_member("%2", span - 1, 1, "%1"),
            ];
            assert_eq!(
                companion_stack_target(&panes).is_some(),
                admits,
                "span {span}"
            );
        }
    }

    #[test]
    fn companion_stack_rejects_grids_mixed_marks_zoom_and_chrome_only() {
        assert!(companion_stack_target(&[companion_member("%1", 0, 40, "")]).is_some());
        let mut zoomed = companion_member("%1", 0, 40, "");
        zoomed.zoomed = true;
        let mut chrome = companion_member("%0", 0, 40, "");
        chrome.chrome = true;
        for panes in [
            vec![],
            vec![
                companion_member("%1", 0, 19, ""),
                companion_member("%2", 20, 20, ""),
            ],
            vec![
                companion_member("%1", 0, 19, "%1"),
                companion_member("%2", 20, 20, "%2"),
            ],
            vec![
                companion_member("%1", 0, 19, "%1"),
                companion_member("%2", 20, 20, ""),
            ],
            vec![zoomed],
            vec![chrome],
        ] {
            assert!(companion_stack_target(&panes).is_none());
        }
    }

    #[test]
    fn companion_stack_ignores_floating_panes_and_sidebar_anchor() {
        let mut chrome = companion_member("%0", 0, 40, "");
        chrome.chrome = true;
        let mut floating = companion_member("%9", 50, 20, "");
        floating.floating = true;
        let panes = [chrome, floating, companion_member("%1", 0, 40, "")];
        assert_eq!(
            companion_stack_target(&panes),
            Some(PaneId::from_parts(MuxName::Tmux, "%1"))
        );
    }

    #[test]
    fn declined_fit_is_skipped_not_fitted_rows() {
        assert!(matches!(parse_fitted_panes("skipped\n"), Ok(None)));
        assert_eq!(
            parse_fitted_panes("%1 65\n").unwrap(),
            Some(std::collections::HashMap::from([(
                PaneId::from_parts(MuxName::Tmux, "%1"),
                crate::mux::FittedPane {
                    rows: 65,
                    cols: None
                }
            ),]))
        );
        assert!(parse_fitted_panes("skipped\n%1 65\n").is_err());
    }

    #[test]
    fn lagging_selection_orders_mru_and_excludes_current_manual_and_equal() {
        let output = "@0 1 200 60 0 latest 1|0:0,\n@1 0 180 50 0 latest 1|100:0,\n@2 0 180 50 2 largest 1|200:0,\n@3 0 180 50 1 smallest 1|300:0,\n@4 0 180 50 3 manual 1|400:0,\n@5 0 200 60 4 latest 1|500:0,\n";
        assert_eq!(
            select_lagging_views(output).unwrap(),
            Some(LaggingViews {
                target: ViewSize {
                    cols: 200,
                    rows: 60
                },
                views: ["@3", "@2", "@1"].map(ViewId::new_unchecked).into(),
                reflow_lines: [("@1", 100), ("@2", 200), ("@3", 300)]
                    .map(|(view, lines)| (ViewId::new_unchecked(view), lines))
                    .into(),
            })
        );
    }

    #[test]
    fn lagging_cost_sums_only_normal_screen_history() {
        let output =
            "@0 1 200 60 0 latest 1|0:0,\n@1 0 180 50 1 latest 1|12000:0,90000:1,8000:0,\n";
        let result = select_lagging_views(output);
        assert!(result.is_ok(), "pane history rows must parse: {result:?}");
        let lag = result.unwrap().unwrap();
        assert_eq!(lag.reflow_lines[&ViewId::new_unchecked("@1")], 20000);
        for history in ["-1:0,", "1:2,", "1:0,extra", "1:0,,", "1:0:0,"] {
            assert!(
                select_lagging_views(&format!("@0 1 200 60 0 latest 1|{history}")).is_err(),
                "malformed pane history: {history}"
            );
        }
    }

    #[test]
    fn detached_views_are_not_fitted_and_malformed_rows_are_rejected() {
        assert_eq!(
            select_lagging_views("@0 1 200 60 0 latest 0|0:0,\n@1 0 180 50 1 latest 0|10:0,")
                .unwrap(),
            None
        );
        for output in [
            "@0 1 wide 60 0 latest 1",
            "@0 1 200 60 0 latest 1 extra",
            "@0 1 200 60 0 unknown 1",
            "not-a-view 1 200 60 0 latest 1",
        ] {
            assert!(select_lagging_views(output).is_err(), "{output}");
        }
    }

    #[test]
    fn session_window_lookup_tracks_matching_and_highest_index_window() {
        let theme = crate::config::ThemeConfig::default();
        let lookup = parse_session_window_lookup(
            "@4\t5\twork\n@2\t1\tzsh\n@9\t3\trimzd\n",
            "rimzd",
            "rimzd",
            &theme,
        );
        assert_eq!(lookup.matching.as_deref(), Some("@9"));
        assert_eq!(lookup.last.as_deref(), Some("@4"));

        let missing = parse_session_window_lookup("@7\t2\twork\n", "rimzd", "rimzd", &theme);
        assert_eq!(missing.matching, None);
        assert_eq!(missing.last.as_deref(), Some("@7"));
    }
}
