use std::io::{self, Write};

use anyhow::Result;
use clap::Args;
use serde::Serialize;

use crate::cli::render::{Cell, Table, cell, paint, palette};
use rimz::agents::{
    AdapterSupport, AreaProgress, GridCell, GridCellState, GridRow, MissingOutcome, ProgressByArea,
    SupportLevel, all_definitions, support_grids, support_levels,
};

use super::GlobalFlags;
use super::render as ui;

const FEATURES_ACTION_NOTE: &str = "note  Steering and Launch configuration rest on the action report (●/◐ = RimZ implements it, not a live agent response).";
const WIRING_ACTION_NOTE: &str = "note  answer, remind, and install rest on the action report (spend and remote on typed adapter facts): ● = RimZ implements it, not a live agent response.";

#[derive(Debug, Args)]
pub struct CoverageArgs {
    /// Emit machine-readable JSON (built-in support levels and support grids)
    /// instead of the human report.
    #[arg(long)]
    json: bool,
    /// Add the mechanism grids: integration concerns and lifecycle hooks.
    #[arg(long)]
    wiring: bool,
}

#[derive(Debug, Serialize)]
struct CoverageReport<'a> {
    adapters: &'a [AdapterSupport],
    features: CoverageMatrix,
    capabilities: CoverageMatrix,
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<CoverageMatrix>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hooks_matrix: Option<CoverageMatrix>,
}

#[derive(Debug, Serialize)]
struct CoverageMatrix {
    agents: Vec<String>,
    rows: Vec<GridRow>,
}

pub fn run(args: CoverageArgs, _globals: &GlobalFlags) -> Result<()> {
    let report = collect_report(args.wiring);

    if args.json {
        return ui::json_pretty(&report);
    }
    render_human(&report, &mut ui::out())?;
    Ok(())
}

fn collect_report(wiring: bool) -> CoverageReport<'static> {
    let adapters = support_levels();
    let grids = support_grids();
    let builtin_kinds: Vec<String> = adapters.iter().map(|entry| entry.kind.clone()).collect();
    let plugin_kinds: Vec<String> = all_definitions()
        .map(|agent| agent.spec().kind)
        .filter(|kind| !builtin_kinds.iter().any(|builtin| builtin == kind))
        .map(str::to_owned)
        .collect();

    CoverageReport {
        adapters,
        features: build_matrix(&grids.features, &builtin_kinds, &plugin_kinds),
        capabilities: build_matrix(&grids.capabilities, &builtin_kinds, &plugin_kinds),
        coverage: wiring.then(|| build_matrix(&grids.wiring, &builtin_kinds, &plugin_kinds)),
        hooks_matrix: wiring.then(|| build_matrix(&grids.lifecycle, &builtin_kinds, &plugin_kinds)),
    }
}

fn build_matrix(
    embedded_rows: &[GridRow],
    builtin_kinds: &[String],
    plugin_kinds: &[String],
) -> CoverageMatrix {
    let mut agents = Vec::with_capacity(builtin_kinds.len() + plugin_kinds.len());
    agents.extend(builtin_kinds.iter().cloned());
    agents.extend(plugin_kinds.iter().cloned());

    let rows = embedded_rows
        .iter()
        .map(|row| {
            let mut cells = Vec::with_capacity(row.cells.len() + plugin_kinds.len());
            cells.extend(row.cells.iter().cloned());
            for _ in plugin_kinds {
                cells.push(GridCell {
                    state: GridCellState::Untested,
                    detail: "untested: plugin adapter".to_owned(),
                });
            }
            GridRow {
                label: row.label.clone(),
                group: row.group.clone(),
                cells,
            }
        })
        .collect();

    CoverageMatrix { agents, rows }
}

fn render_human(report: &CoverageReport<'_>, w: &mut impl Write) -> io::Result<()> {
    writeln!(w, "{}", paint(palette::header(), "RimZ coverage"))?;
    if !report.adapters.is_empty() {
        render_support_levels(w, report.adapters)?;
    }
    render_matrix(
        w,
        "WHAT EACH AGENT GIVES YOU",
        "FEATURE",
        Some(FEATURES_ACTION_NOTE),
        &report.features,
    )?;
    if let Some(coverage) = &report.coverage {
        render_matrix(
            w,
            "WIRING — INTEGRATION CONCERNS",
            "CONCERN",
            Some(WIRING_ACTION_NOTE),
            coverage,
        )?;
    }
    if let Some(hooks) = &report.hooks_matrix {
        render_matrix(w, "WIRING — LIFECYCLE HOOKS", "SIGNAL", None, hooks)?;
    }
    Ok(())
}

fn render_support_levels(w: &mut impl Write, adapters: &[AdapterSupport]) -> io::Result<()> {
    section(w, "SUPPORT LEVELS")?;
    let mut table = Table::new([
        "AGENT",
        "VERSION",
        "LEVEL",
        "state",
        "live_figures",
        "history",
        "account",
        "asks",
        "subagents",
        "control",
        "launch",
    ])
    .right(&[3, 4, 5, 6, 7, 8, 9, 10]);
    for adapter in adapters {
        let version = match adapter.tested_version.as_deref() {
            Some(version) => cell(version),
            None => cell("none").fg(palette::faint()),
        };
        let (level_label, level_style) = support_level_parts(adapter.level);
        let ProgressByArea {
            state,
            live_figures,
            history,
            account,
            asks,
            subagents,
            control,
            launch,
        } = adapter.progress;
        table.row([
            cell(adapter.kind.as_str()).fg(palette::identity(&adapter.kind)),
            version,
            cell(level_label).fg(level_style),
            progress_cell(state),
            progress_cell(live_figures),
            progress_cell(history),
            progress_cell(account),
            progress_cell(asks),
            progress_cell(subagents),
            progress_cell(control),
            progress_cell(launch),
        ]);
    }
    table.render(w)?;

    let with_missing: Vec<&AdapterSupport> = adapters
        .iter()
        .filter(|adapter| !adapter.missing.is_empty())
        .collect();
    if !with_missing.is_empty() {
        section(w, "MISSING FOR USABLE")?;
        let mut missing_table = Table::new(["AGENT", "MISSING"]);
        for adapter in with_missing {
            let items: Vec<String> = adapter
                .missing
                .iter()
                .map(|item| {
                    let outcome = match item.outcome {
                        MissingOutcome::Untested => "untested",
                        MissingOutcome::Unsupported => "unsupported",
                    };
                    format!("{} ({outcome})", item.id)
                })
                .collect();
            missing_table.row([
                cell(adapter.kind.as_str()).fg(palette::identity(&adapter.kind)),
                cell(items.join(", ")).fg(palette::muted()),
            ]);
        }
        missing_table.render(w)?;
    }
    Ok(())
}

fn support_level_parts(level: SupportLevel) -> (&'static str, anstyle::Style) {
    use crate::cli::render::status::{StateRole, role};
    match level {
        SupportLevel::Full => ("Full", role(StateRole::Success).bold()),
        SupportLevel::Usable => ("Usable", role(StateRole::Success)),
        SupportLevel::NotYetUsable => ("not yet Usable", role(StateRole::Waiting)),
    }
}

fn progress_cell(progress: AreaProgress) -> Cell {
    use crate::cli::render::status::{StateRole, role};
    let text = format!("{}/{}", progress.supplied, progress.applicable);
    if progress.applicable == 0 || progress.supplied == 0 {
        cell(text).fg(palette::faint())
    } else if progress.supplied == progress.applicable {
        cell(text).fg(role(StateRole::Success))
    } else {
        cell(text)
    }
}

fn section(w: &mut impl Write, title: &str) -> io::Result<()> {
    writeln!(w)?;
    writeln!(w, "{}", paint(palette::header(), title))
}

fn render_matrix(
    w: &mut impl Write,
    title: &str,
    detail_label_header: &str,
    action_note: Option<&str>,
    matrix: &CoverageMatrix,
) -> io::Result<()> {
    section(w, title)?;
    render_grids(w, matrix)?;
    render_legend(w)?;
    if let Some(note) = action_note {
        writeln!(w, "  {}", paint(palette::faint(), note))?;
    }
    render_detail(w, detail_label_header, matrix)
}

fn render_grids(w: &mut impl Write, matrix: &CoverageMatrix) -> io::Result<()> {
    for (group_idx, group_rows) in matrix.rows.chunk_by(|a, b| a.group == b.group).enumerate() {
        if group_idx > 0 {
            writeln!(w)?;
        }
        if let Some(group_name) = group_rows[0].group.as_deref() {
            writeln!(w, "{}", paint(palette::accent().bold(), group_name))?;
        }
        let headers = std::iter::once("AGENT".to_owned())
            .chain(group_rows.iter().map(|row| row.label.clone()));
        let mut table = Table::new(headers);
        for (agent_idx, agent) in matrix.agents.iter().enumerate() {
            let cells = std::iter::once(cell(agent.as_str()).fg(palette::identity(agent))).chain(
                group_rows
                    .iter()
                    .map(|row| matrix_cell(row.cells[agent_idx].state)),
            );
            table.row(cells);
        }
        table.render(w)?;
    }
    Ok(())
}

fn show_in_detail(state: GridCellState) -> bool {
    matches!(
        state,
        GridCellState::Partial | GridCellState::Absent | GridCellState::NotApplicable
    )
}

fn render_detail(
    w: &mut impl Write,
    label_header: &str,
    matrix: &CoverageMatrix,
) -> io::Result<()> {
    let mut table = Table::new([label_header, "DETAIL"]);
    let mut any_rows = false;
    for (agent_idx, agent) in matrix.agents.iter().enumerate() {
        let notable: Vec<(&GridRow, &GridCell)> = matrix
            .rows
            .iter()
            .filter_map(|row| {
                let entry = &row.cells[agent_idx];
                show_in_detail(entry.state).then_some((row, entry))
            })
            .collect();
        if notable.is_empty() {
            continue;
        }
        any_rows = true;
        table.section(agent);
        for (row, entry) in notable {
            let (glyph, style) = matrix_parts(entry.state);
            table.row([
                cell(row.label.as_str()).fg(palette::accent()),
                cell(format!("{glyph} {}", entry.detail)).fg(style),
            ]);
        }
    }
    if !any_rows {
        return Ok(());
    }
    writeln!(w)?;
    writeln!(w, "{}", paint(palette::header(), "DETAIL"))?;
    table.render(w)
}

fn render_legend(w: &mut impl Write) -> io::Result<()> {
    let entries = [
        (GridCellState::Ok, "proven"),
        (GridCellState::Partial, "partial"),
        (GridCellState::Absent, "unsupported"),
        (GridCellState::Untested, "untested"),
        (GridCellState::NotApplicable, "n/a"),
    ];
    write!(w, "  {}", paint(palette::faint(), "legend"))?;
    for (idx, (state, label)) in entries.into_iter().enumerate() {
        let (glyph, style) = matrix_parts(state);
        let sep = if idx == 0 { " " } else { "   " };
        write!(
            w,
            "{sep}{} {}",
            paint(style, glyph),
            paint(palette::faint(), label)
        )?;
    }
    writeln!(w)
}

fn matrix_cell(value: GridCellState) -> Cell {
    let (glyph, style) = matrix_parts(value);
    cell(glyph).fg(style)
}

fn matrix_parts(value: GridCellState) -> (&'static str, anstyle::Style) {
    use crate::cli::render::status::{StateRole, role};
    let style = match value {
        GridCellState::Ok => role(StateRole::Success),
        GridCellState::Partial => role(StateRole::Waiting),
        GridCellState::Absent => role(StateRole::Unavailable),
        GridCellState::Untested => role(StateRole::Unknown),
        GridCellState::NotApplicable => palette::faint(),
    };
    (value.glyph(), style)
}

#[cfg(test)]
mod tests;
