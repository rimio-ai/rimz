//! KDL layout rendering for the Zellij backend: session birth (working tab,
//! daemon view, resumed agents), the `new-tab --layout` background view, and
//! the RAII temp file the async `--default-layout` parse reads from. Pure
//! `&options → String` renderers — no backend state, no subprocess.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::MuxStatusBar;
use crate::ids::MuxName;
use crate::mux::{
    BackgroundViewOptions, DaemonView, HostPane, LayoutColumn, Result, ResumeTab,
    SidebarPaneOptions, TabOptions, sidebar_serve_args,
};
use crate::pane::SIDEBAR_CHROME_TITLE;

pub(super) struct TempLayoutFile {
    path: PathBuf,
}

impl TempLayoutFile {
    pub(super) fn new(contents: String) -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "rimz-zellij-layout-{}-{}.kdl",
            std::process::id(),
            uuid::Uuid::now_v7().simple(),
        ));
        std::fs::write(&path, contents)?;
        Ok(Self { path })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempLayoutFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The one-row compact-bar plugin pane. Supplying our own layout replaces
/// Zellij's built-in tab/status bar. On and compact modes re-add this pane;
/// off omits it. Must stay multi-line: Zellij's KDL parser rejects the
/// single-line `pane {{ plugin … }}` form.
const COMPACT_BAR_KDL: &str = r#"pane size=1 borderless=true {
        plugin location="zellij:compact-bar"
    }"#;

fn status_bar_kdl(mode: MuxStatusBar) -> &'static str {
    match mode {
        MuxStatusBar::On | MuxStatusBar::Compact => COMPACT_BAR_KDL,
        MuxStatusBar::Off => "",
    }
}

/// The left `rimz sidebar serve` pane every Zellij view carries, as a KDL `pane`
/// block. `cwd` is spelled only when the pane can't inherit the server's working
/// directory — the `new-tab --layout` path ([`render_background_view_layout`]).
/// Birth layouts pass `None`: the birth command is spawned in the room's
/// directory, and a detached birth drops `--default-cwd`.
fn sidebar_pane_kdl(
    opts: &SidebarPaneOptions,
    cwd: Option<&Path>,
    width_percent: u16,
) -> Result<String> {
    let rimz_bin = kdl_string(&opts.rimz_bin.to_string_lossy())?;
    // Fixed-size layout panes are resize-pinned by Zellij, so every sidebar
    // spells the shared view proportion on the same 5% grid as live targets.
    let size = kdl_string(&format!("{}%", width_percent.clamp(1, 100)))?;
    let pane_name = kdl_string(SIDEBAR_CHROME_TITLE)?;
    let cwd_attr = match cwd {
        Some(cwd) => format!(" cwd={}", kdl_string(&cwd.to_string_lossy())?),
        None => String::new(),
    };
    let serve_args = sidebar_serve_args(MuxName::Zellij, opts)
        .into_iter()
        .map(|arg| kdl_string(&arg))
        .collect::<Result<Vec<_>>>()?
        .join(" ");
    Ok(format!(
        r#"pane size={size} name={pane_name} borderless=true{cwd_attr} {{
            command {rimz_bin}
            args {serve_args}
            start_suspended false
            close_on_exit true
        }}"#,
    ))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BirthTabOrder {
    /// Emit `[daemon?, resume..., work]`: Zellij through 0.45.x honors
    /// `tab focus=true` during detached birth, so `daemon` can be born first.
    DaemonFirst,
    /// Emit the focused tab first (`tab_id = 0`), then `daemon` (`tab_id = 1`,
    /// position 1), then any remaining tabs: Zellij 0.46+ drops
    /// `tab focus=true` during detached birth and falls back to
    /// `global_last_active_tab_id = 0` on first attach, so putting the focused
    /// tab at `tab_id = 0` and moving `daemon` left to position 0 preserves
    /// both first-attach focus and visual tab order.
    FocusedFirst,
}

/// The session-birth layout for a room that leads with a daemon view and/or
/// re-seeds prior agents. Resumed agents only come back as command panes the
/// birth layout spells out. Under [`BirthTabOrder::DaemonFirst`] (Zellij
/// through 0.45.x), tabs emit as `[daemon?, resume..., work]`, with
/// `focus=true` on the most-recently-active resumed channel or else the working
/// terminal. Under [`BirthTabOrder::FocusedFirst`] (Zellij 0.46+), when a
/// daemon view is present the focused tab emits first (`tab_id = 0`) and the
/// daemon tab second (`tab_id = 1`, position 1) so detached birth leaves
/// `global_last_active_tab_id = 0` on the focused tab before the backend moves
/// the daemon tab left to position 0.
///
/// The same renderer also births the plain room (`None`, empty resume set). The
/// bare `tab` nodes are load-bearing: on Zellij 0.44.3 a layout carrying a
/// `new_tab_template` but no tab node kills the background session instead of
/// creating the implicit first tab. The terminal in the template is an explicit
/// `pane focus=true`, not Zellij's `children` placeholder; nested `children`
/// creates the right terminal on 0.44.3 but leaves focus stranded on the
/// sidebar in newly-created tabs. The visible layout pins the sidebar/work
/// split above the compact-bar unless `status_bar` is off. Zellij's
/// `auto_layout=false` plus `stacked_resize=true` leaves no-direction pane
/// opens and closes on the focused-pane native split path instead of a root
/// swap layout. All panes inherit the server's working directory, the one the
/// birth command is spawned in, except the daemon hosts and resumed agents,
/// which carry their own worktree cwd.
///
/// Zellij 0.45 defaults `stacked_pane_list` on, which marks collapsed stack
/// members suppressed and gives every member the stack's full geometry. RimZ
/// keeps the classic representation so every agent remains observable with its
/// own rect; older hosts ignore the unknown option.
///
/// The tail carries every session-scoped option RimZ asserts: a detached birth
/// drops CLI flags, while layout options merge absolutely through the one
/// configuration channel the detached server preserves. It leads with
/// `default_mode "locked"`, outside the shared option list because a live
/// reconfigure cannot move the saved default: Zellij 0.44.2 through 0.45.1 start
/// every attaching client in the session's saved mode and ignore the attach's
/// `--default-mode`, so only the birth layout lands a client in locked mode.
pub(super) fn render_session_layout(
    opts: &SidebarPaneOptions,
    daemon: Option<&DaemonView>,
    resume: &[ResumeTab],
    plugins: Option<&kdl::KdlDocument>,
    tab_order: BirthTabOrder,
) -> Result<String> {
    // The explicit tabs instantiate on the detached background session at
    // birth; only the `new_tab_template` waits for an attached client. Both
    // carry the same bounded step, derived from the launch probe when known.
    let percent = opts
        .target
        .zellij_step(
            opts.detected_view_size.map(|(cols, _)| cols),
            opts.max_percent,
        )
        .0;
    let sidebar = sidebar_pane_kdl(opts, None, percent)?;
    let status_bar = status_bar_kdl(opts.config.status_bar);

    let daemon_tab = match daemon {
        Some(daemon) => {
            let daemon_name = kdl_string(&daemon.name)?;
            let body = render_daemon_columns(
                &sidebar,
                &daemon.content,
                &daemon.hosts,
                &daemon.loop_panel,
                percent,
                8,
            )?;
            Some(format!(
                r#"    tab name={daemon_name} {{
{body}
        {status_bar}
    }}
"#,
            ))
        }
        None => None,
    };

    // One tab per resumed channel, focusing the first (most-recently-active).
    let mut agent_tabs = Vec::with_capacity(resume.len());
    for (index, tab) in resume.iter().enumerate() {
        let tab_name = kdl_string(&tab.label)?;
        let mut position = 0;
        let focus_position = tab.layout.focus_position();
        let mut agent_panes = String::new();
        for column in &tab.layout.columns {
            agent_panes.push_str(&render_tab_column(
                column,
                &tab.cwd,
                &tab.env,
                &mut position,
                focus_position,
                16,
            )?);
        }
        let body = render_sidebar_work_area(&sidebar, &agent_panes, 8);
        let focus_attr = if index == 0 { " focus=true" } else { "" };
        agent_tabs.push(format!(
            r#"    tab name={tab_name}{focus_attr} {{
{body}
        {status_bar}
    }}
"#,
        ));
    }

    // The free working terminal: focused only when no resumed agent took focus.
    let work_focus = if resume.is_empty() { " focus=true" } else { "" };
    let work_pane = render_plain_terminal_pane()?;
    let work_body = render_sidebar_work_area(&sidebar, &work_pane, 8);
    let work_tab = format!(
        r#"    tab{work_focus} {{
{work_body}
        {status_bar}
    }}
"#,
    );
    let mut tabs = String::new();
    match tab_order {
        BirthTabOrder::DaemonFirst => {
            if let Some(daemon_tab) = daemon_tab {
                tabs.push_str(&daemon_tab);
            }
            for tab in agent_tabs {
                tabs.push_str(&tab);
            }
            tabs.push_str(&work_tab);
        }
        BirthTabOrder::FocusedFirst => {
            let mut agent_tabs = agent_tabs.into_iter();
            if let Some(first_agent) = agent_tabs.next() {
                tabs.push_str(&first_agent);
                if let Some(daemon_tab) = daemon_tab {
                    tabs.push_str(&daemon_tab);
                }
                for tab in agent_tabs {
                    tabs.push_str(&tab);
                }
                tabs.push_str(&work_tab);
            } else {
                tabs.push_str(&work_tab);
                if let Some(daemon_tab) = daemon_tab {
                    tabs.push_str(&daemon_tab);
                }
            }
        }
    }
    let new_tab_pane = render_plain_terminal_pane()?;
    let new_tab_body = render_sidebar_work_area(&sidebar, &new_tab_pane, 8);
    let session_options = super::zellij_session_options(&opts.config.zellij)
        .into_iter()
        .map(|option| format!("{} {}\n", option.key, option.value.kdl()))
        .collect::<String>();
    let background_plugins = plugins.map_or_else(String::new, |plugins| {
        let mut block = kdl::KdlNode::new("load_plugins");
        block.set_children(plugins.clone());
        block.to_string()
    });
    Ok(format!(
        r#"layout {{
    new_tab_template {{
{new_tab_body}
        {status_bar}
    }}
{tabs}}}
default_mode "locked"
{session_options}{background_plugins}"#,
    ))
}

fn kdl_string(value: &str) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|err| super::output_error(format!("escaping layout string: {err}")))
}

/// A tab layout born `sidebar | content | hosts…`: the global sidebar docked on
/// the left, content panes in the middle, daemon hosts stacked on the right when
/// present, and the optional compact-bar below. The render and daemon columns
/// share the sidebar width verdict; content absorbs the center remainder.
/// Supplying this as `new-tab --layout` overrides the session template, so the
/// sidebar is spelled out here rather than inherited. The sidebar runs from its
/// own worktree cwd and each command pane from its own `cwd`. Every command pane
/// closes with its process (`close_on_exit true`): an exit means it is gone.
pub(super) fn render_background_view_layout(opts: &BackgroundViewOptions) -> Result<String> {
    // `new-tab --layout` does not set a tab `--default-cwd`, so the sidebar pane
    // spells its own worktree cwd; each command pane carries its own. The view
    // can be opened before the launch attaches a client, so it sizes
    // detached-safe.
    let percent = opts
        .sidebar
        .target
        .zellij_step(
            opts.sidebar.detected_view_size.map(|(cols, _)| cols),
            opts.sidebar.max_percent,
        )
        .0;
    let sidebar = sidebar_pane_kdl(&opts.sidebar, Some(&opts.sidebar.cwd), percent)?;
    let status_bar = status_bar_kdl(opts.sidebar.config.status_bar);
    let body = render_daemon_columns(
        &sidebar,
        &opts.view.content,
        &opts.view.hosts,
        &opts.view.loop_panel,
        percent,
        4,
    )?;
    // The body (sidebar + work area) is a nested vertical split above the
    // optional one-row compact-bar.
    Ok(format!(
        r#"layout {{
{body}
    {status_bar}
}}
"#,
    ))
}

/// A user-opened tab born with the global sidebar docked on the left and the
/// caller's columns to the right. Columns split vertically; rows inside a
/// column either tile horizontally or render as a Zellij stack. Every command
/// pane shares `opts.sidebar.cwd`. The sidebar uses the resolved 5% step of the
/// current live target because Zellij resize-pins fixed-size layout panes.
pub(super) fn render_tab_layout(opts: &TabOptions, sidebar_percent: u16) -> Result<String> {
    opts.panes.leading_pane("zellij")?;
    if !opts.dock_sidebar {
        return render_undocked_tab_layout(opts);
    }
    let sidebar = sidebar_pane_kdl(&opts.sidebar, Some(&opts.sidebar.cwd), sidebar_percent)?;
    let status_bar = status_bar_kdl(opts.sidebar.config.status_bar);
    let mut position = 0;
    let focus_position = opts.panes.focus_position();
    let mut columns = String::new();
    for column in &opts.panes.columns {
        columns.push_str(&render_tab_column(
            column,
            &opts.sidebar.cwd,
            &opts.env,
            &mut position,
            focus_position,
            12,
        )?);
    }
    let body = render_sidebar_work_area(&sidebar, &columns, 4);
    Ok(format!(
        r#"layout {{
{body}
    {status_bar}
}}
"#,
    ))
}

fn render_undocked_tab_layout(opts: &TabOptions) -> Result<String> {
    let status_bar = status_bar_kdl(opts.sidebar.config.status_bar);
    let mut position = 0;
    let focus_position = opts.panes.focus_position();
    let mut columns = String::new();
    for column in &opts.panes.columns {
        columns.push_str(&render_tab_column(
            column,
            &opts.sidebar.cwd,
            &opts.env,
            &mut position,
            focus_position,
            8,
        )?);
    }
    Ok(format!(
        r#"layout {{
    pane split_direction="vertical" {{
{columns}    }}
    {status_bar}
}}
"#,
    ))
}

fn render_daemon_columns(
    sidebar: &str,
    content: &[HostPane],
    daemons: &[HostPane],
    loop_panel: &HostPane,
    width_percent: u16,
    indent: usize,
) -> Result<String> {
    let base = " ".repeat(indent);
    let child = " ".repeat(indent + 4);
    let content_col = render_content_column(content, indent + 4)?;
    let daemon_column = render_daemon_column(daemons, loop_panel, width_percent, indent + 4)?;
    Ok(format!(
        r#"{base}pane split_direction="vertical" {{
{child}{sidebar}
{content_col}{daemon_column}{base}}}
"#,
    ))
}

fn render_content_column(content: &[HostPane], indent: usize) -> Result<String> {
    match content {
        [] => Err(super::output_error("daemon view has no content panes")),
        [pane] => render_managed_command_pane(&pane.argv, &pane.cwd, false, indent, None),
        panes => {
            let mut rendered = String::new();
            for pane in panes {
                rendered.push_str(&render_managed_command_pane(
                    &pane.argv,
                    &pane.cwd,
                    false,
                    indent + 4,
                    None,
                )?);
            }
            let base = " ".repeat(indent);
            Ok(format!(
                r#"{base}pane split_direction="horizontal" {{
{rendered}{base}}}
"#,
            ))
        }
    }
}

fn render_daemon_column(
    daemons: &[HostPane],
    loop_panel: &HostPane,
    width_percent: u16,
    indent: usize,
) -> Result<String> {
    let size = format!("{}%", width_percent);
    match daemons {
        [] => render_managed_command_pane(
            &loop_panel.argv,
            &loop_panel.cwd,
            true,
            indent,
            Some(&size),
        ),
        daemons => {
            let mut rendered = String::new();
            for (index, daemon) in daemons.iter().enumerate() {
                rendered.push_str(&render_managed_command_pane(
                    &daemon.argv,
                    &daemon.cwd,
                    index == 0,
                    indent + 4,
                    None,
                )?);
            }
            rendered.push_str(&render_managed_command_pane(
                &loop_panel.argv,
                &loop_panel.cwd,
                false,
                indent + 4,
                None,
            )?);
            let base = " ".repeat(indent);
            let size = kdl_string(&size)?;
            Ok(format!(
                r#"{base}pane size={size} split_direction="horizontal" {{
{rendered}{base}}}
"#,
            ))
        }
    }
}

fn render_sidebar_work_area(sidebar: &str, work_panes: &str, indent: usize) -> String {
    let base = " ".repeat(indent);
    let child = " ".repeat(indent + 4);
    format!(
        r#"{base}pane split_direction="vertical" {{
{child}{sidebar}
{child}pane split_direction="vertical" {{
{work_panes}{child}}}
{base}}}
"#,
    )
}

fn render_plain_terminal_pane() -> Result<String> {
    let name = crate::proc::shell_pane_name();
    Ok(format!(
        "{}pane focus=true name={}\n",
        " ".repeat(16),
        kdl_string(&name)?,
    ))
}

fn render_tab_column(
    column: &LayoutColumn,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    position: &mut usize,
    focus_position: usize,
    indent: usize,
) -> Result<String> {
    let (first, rows) = column.split_leading("zellij")?;
    let mut take_focus = || {
        let focus = *position == focus_position;
        *position += 1;
        focus
    };
    if rows.is_empty() {
        return render_command_pane(first, cwd, env, take_focus(), indent);
    }
    let mut rendered = String::new();
    for pane in std::iter::once(first).chain(rows) {
        rendered.push_str(&render_command_pane(
            pane,
            cwd,
            env,
            take_focus(),
            indent + 4,
        )?);
    }
    let base = " ".repeat(indent);
    let container = if column.stacked {
        r#"pane stacked=true"#
    } else {
        r#"pane split_direction="horizontal""#
    };
    Ok(format!(
        r#"{base}{container} {{
{rendered}{base}}}
"#,
    ))
}

/// One command pane in a tab's right side (`argv` run in `cwd`), indented to
/// nest under the split that contains it. Born unsuspended and closing with its
/// process — an exit means the pane is gone. `focus` pins the tab's focus on it.
fn render_command_pane(
    pane: &crate::mux::PaneCmd,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    focus: bool,
    indent: usize,
) -> Result<String> {
    let fallback = super::pane_short_name(&pane.argv);
    let name = pane.name.as_deref().or(fallback.as_deref());
    let argv = super::env_prefixed(env, pane.argv.clone());
    render_named_command_pane(&argv, cwd, focus, indent, None, name)
}

fn render_managed_command_pane(
    argv: &[String],
    cwd: &Path,
    focus: bool,
    indent: usize,
    size: Option<&str>,
) -> Result<String> {
    render_named_command_pane(argv, cwd, focus, indent, size, Some(&argv.join(" ")))
}

fn render_named_command_pane(
    argv: &[String],
    cwd: &Path,
    focus: bool,
    indent: usize,
    size: Option<&str>,
    name: Option<&str>,
) -> Result<String> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| super::output_error("command pane has no program"))?;
    let program = kdl_string(program)?;
    let cwd = kdl_string(&cwd.to_string_lossy())?;
    let size_attr = match size {
        Some(size) => format!(" size={}", kdl_string(size)?),
        None => String::new(),
    };
    let name_attr = match name {
        Some(name) => format!(" name={}", kdl_string(name)?),
        None => String::new(),
    };
    let focus_attr = if focus { " focus=true" } else { "" };
    let args_line = if args.is_empty() {
        String::new()
    } else {
        let rendered = args
            .iter()
            .map(|arg| kdl_string(arg))
            .collect::<Result<Vec<_>>>()?
            .join(" ");
        format!("\n{}args {rendered}", " ".repeat(indent + 4))
    };
    let base = " ".repeat(indent);
    let child = " ".repeat(indent + 4);
    Ok(format!(
        r#"{base}pane{size_attr}{focus_attr}{name_attr} cwd={cwd} {{
{child}command {program}{args_line}
{child}start_suspended false
{child}close_on_exit true
{base}}}
"#,
    ))
}

#[cfg(test)]
mod tests;
