use std::collections::BTreeMap;
use std::fmt::Write as _;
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
        let path = crate::utils::env::temp_dir().join(format!(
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

const COMPACT_BAR_KDL: &str = r#"pane size=1 borderless=true {
        plugin location="zellij:compact-bar"
    }"#;

fn status_bar_kdl(mode: MuxStatusBar) -> &'static str {
    match mode {
        MuxStatusBar::On | MuxStatusBar::Compact => COMPACT_BAR_KDL,
        MuxStatusBar::Off => "",
    }
}

fn sidebar_pane_kdl(opts: &SidebarPaneOptions, cwd: Option<&Path>, width_percent: u16) -> String {
    let rimz_bin = kdl_string(&opts.rimz_bin.to_string_lossy());
    let size = kdl_string(&format!("{}%", width_percent.clamp(1, 100)));
    let pane_name = kdl_string(SIDEBAR_CHROME_TITLE);
    let cwd_attr = match cwd {
        Some(cwd) => format!(" cwd={}", kdl_string(&cwd.to_string_lossy())),
        None => String::new(),
    };
    let serve_args = sidebar_serve_args(MuxName::Zellij, opts)
        .into_iter()
        .map(|arg| kdl_string(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        r#"pane size={size} name={pane_name} borderless=true{cwd_attr} {{
            command {rimz_bin}
            args {serve_args}
            start_suspended false
            close_on_exit true
        }}"#,
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BirthTabOrder {
    DaemonFirst,
    FocusedFirst,
}

pub(super) fn render_session_layout(
    opts: &SidebarPaneOptions,
    background_views: &[DaemonView],
    resume: &[ResumeTab],
    plugins: Option<&kdl::KdlDocument>,
    tab_order: BirthTabOrder,
) -> Result<String> {
    let percent = opts
        .target
        .zellij_step(
            opts.detected_view_size.map(|(cols, _)| cols),
            opts.max_percent,
        )
        .0;
    let sidebar = sidebar_pane_kdl(opts, None, percent);
    let status_bar = status_bar_kdl(opts.config.status_bar);

    let mut leading_tabs = Vec::new();
    let mut trailing_tabs = Vec::new();
    for view in background_views {
        let view_name = kdl_string(&view.name);
        let body = render_background_view_panes(&sidebar, &view.panes, 8)?;
        let rendered = format!(
            r#"    tab name={view_name} {{
{body}
        {status_bar}
    }}
"#,
        );
        if view.lead {
            leading_tabs.push(rendered);
        } else {
            trailing_tabs.push(rendered);
        }
    }

    let mut agent_tabs = Vec::with_capacity(resume.len());
    for (index, tab) in resume.iter().enumerate() {
        let tab_name = kdl_string(&tab.label);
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

    let work_focus = if resume.is_empty() { " focus=true" } else { "" };
    let work_pane = render_plain_terminal_pane();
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
            for tab in leading_tabs {
                tabs.push_str(&tab);
            }
            for tab in agent_tabs {
                tabs.push_str(&tab);
            }
            tabs.push_str(&work_tab);
            for tab in trailing_tabs {
                tabs.push_str(&tab);
            }
        }
        BirthTabOrder::FocusedFirst => {
            let mut agent_tabs = agent_tabs.into_iter();
            if let Some(first_agent) = agent_tabs.next() {
                tabs.push_str(&first_agent);
                for tab in leading_tabs {
                    tabs.push_str(&tab);
                }
                for tab in agent_tabs {
                    tabs.push_str(&tab);
                }
                tabs.push_str(&work_tab);
            } else {
                tabs.push_str(&work_tab);
                for tab in leading_tabs {
                    tabs.push_str(&tab);
                }
            }
            for tab in trailing_tabs {
                tabs.push_str(&tab);
            }
        }
    }
    let new_tab_pane = render_plain_terminal_pane();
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

fn kdl_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                let _ = write!(out, "\\u{{{:04x}}}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

pub(super) fn render_background_view_layout(opts: &BackgroundViewOptions) -> Result<String> {
    let percent = opts
        .sidebar
        .target
        .zellij_step(
            opts.sidebar.detected_view_size.map(|(cols, _)| cols),
            opts.sidebar.max_percent,
        )
        .0;
    let sidebar = sidebar_pane_kdl(&opts.sidebar, Some(&opts.sidebar.cwd), percent);
    let status_bar = status_bar_kdl(opts.sidebar.config.status_bar);
    let body = render_background_view_panes(&sidebar, &opts.view.panes, 4)?;
    Ok(format!(
        r#"layout {{
{body}
    {status_bar}
}}
"#,
    ))
}

pub(super) fn render_tab_layout(opts: &TabOptions, sidebar_percent: u16) -> Result<String> {
    opts.panes.leading_pane("zellij")?;
    let sidebar = sidebar_pane_kdl(&opts.sidebar, Some(&opts.sidebar.cwd), sidebar_percent);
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

fn render_background_view_panes(
    sidebar: &str,
    panes: &[HostPane],
    indent: usize,
) -> Result<String> {
    if panes.is_empty() {
        return Err(super::output_error("background view has no panes"));
    }
    let base = " ".repeat(indent);
    let child = " ".repeat(indent + 4);
    let mut rendered = String::new();
    for (index, pane) in panes.iter().enumerate() {
        rendered.push_str(&render_managed_command_pane(
            &pane.argv,
            &pane.cwd,
            index == 0,
            indent + 4,
        )?);
    }
    Ok(format!(
        r#"{base}pane split_direction="vertical" {{
{child}{sidebar}
{rendered}{base}}}
"#,
    ))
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

fn render_plain_terminal_pane() -> String {
    let name = crate::proc::shell_pane_name();
    format!(
        "{}pane focus=true name={}\n",
        " ".repeat(16),
        kdl_string(&name)
    )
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
    render_named_command_pane(&argv, cwd, focus, indent, name)
}

fn render_managed_command_pane(
    argv: &[String],
    cwd: &Path,
    focus: bool,
    indent: usize,
) -> Result<String> {
    render_named_command_pane(argv, cwd, focus, indent, Some(&argv.join(" ")))
}

fn render_named_command_pane(
    argv: &[String],
    cwd: &Path,
    focus: bool,
    indent: usize,
    name: Option<&str>,
) -> Result<String> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| super::output_error("command pane has no program"))?;
    let program = kdl_string(program);
    let cwd = kdl_string(&cwd.to_string_lossy());
    let name_attr = match name {
        Some(name) => format!(" name={}", kdl_string(name)),
        None => String::new(),
    };
    let focus_attr = if focus { " focus=true" } else { "" };
    let args_line = if args.is_empty() {
        String::new()
    } else {
        let rendered = args
            .iter()
            .map(|arg| kdl_string(arg))
            .collect::<Vec<_>>()
            .join(" ");
        format!("\n{}args {rendered}", " ".repeat(indent + 4))
    };
    let base = " ".repeat(indent);
    let child = " ".repeat(indent + 4);
    Ok(format!(
        r#"{base}pane{focus_attr}{name_attr} cwd={cwd} {{
{child}command {program}{args_line}
{child}start_suspended false
{child}close_on_exit true
{base}}}
"#,
    ))
}

#[cfg(test)]
mod tests;
