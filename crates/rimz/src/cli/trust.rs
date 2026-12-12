//! `rimz trust` — manage project and provider folder-trust grants.
//!
//! Three subcommands: `status` (default), `grant`, `revoke`. Status re-hashes
//! the live `.rimz/config.toml`, repository Markdown definitions under
//! `.rimz/{agents,subagents,teams,traits}/*.md`, and claiming
//! `.rimz/workflows/<name>/` folders every call, so a drifted hash surfaces as
//! `stale` automatically — no separate sweep needed.

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde::Serialize;
use similar::{ChangeTag, TextDiff};
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{GlobalFlags, folder_trust};
use crate::cli::render;
use rimz::agents::FolderTrust;
use rimz::trust::{self, SurfaceDiffEntry, SurfaceDiffKind, TrustReport, TrustState};
use rimz::workspace::WorkspaceResolver;

#[derive(Debug, Args)]
pub struct TrustArgs {
    #[command(subcommand)]
    command: Option<TrustSubcmd>,
    /// Emit JSON instead of the human-readable summary.
    #[arg(long, global = true)]
    json: bool,
}

/// Typed parse failure for the retired `rimz trust grant --agents` flag.
#[derive(Clone, Copy, Debug)]
struct RetiredAgentsFlagErr;

impl std::fmt::Display for RetiredAgentsFlagErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("`--agents` was replaced by `--harness`")
    }
}

impl std::error::Error for RetiredAgentsFlagErr {}

/// Clap value parser for the hidden retired `--agents` flag on `rimz trust grant`.
fn parse_retired_agents_flag(_raw: &str) -> std::result::Result<String, RetiredAgentsFlagErr> {
    Err(RetiredAgentsFlagErr)
}

#[derive(Debug, Subcommand)]
enum TrustSubcmd {
    /// Show the trust state for the current workspace.
    Status,
    /// Pin the current executable-surface hash as trusted.
    Grant {
        /// Grant only machine-wide empty-directory folder trust, not project trust.
        #[arg(long)]
        empty_dir: bool,
        /// Also grant folder trust for detected harnesses (all, or selected).
        #[arg(
            id = "harness",
            long = "harness",
            value_name = "HARNESS",
            num_args = 0..,
            value_delimiter = ',',
            action = clap::ArgAction::Append
        )]
        agents: Option<Vec<String>>,
        /// Retired; use `--harness`.
        #[arg(
            id = "agents",
            long = "agents",
            value_name = "AGENTS",
            hide = true,
            num_args = 0..,
            default_missing_value = "",
            action = clap::ArgAction::Append,
            value_parser = parse_retired_agents_flag
        )]
        _retired_agents: Option<Vec<String>>,
    },
    /// Drop the trust grant; the next read of the project executable surface is untrusted.
    Revoke,
}

pub fn run(args: TrustArgs, globals: &GlobalFlags) -> Result<()> {
    let command = args.command.unwrap_or(TrustSubcmd::Status);
    if let TrustSubcmd::Grant {
        empty_dir: true,
        agents,
        ..
    } = command
    {
        return grant_empty_dir(agents.as_deref(), args.json);
    }
    let workspace = WorkspaceResolver::resolve(".", globals.root.clone())
        .context("resolving current workspace")?;
    let report = match &command {
        TrustSubcmd::Status => {
            trust::status(&workspace.project_root).context("reading trust state")?
        }
        TrustSubcmd::Grant { .. } => {
            trust::clear_folder_trust_dismissal(&workspace.project_root)
                .context("clearing folder-trust decline")?;
            trust::grant(&workspace.project_root).context("granting trust")?
        }
        TrustSubcmd::Revoke => trust::revoke(&workspace.project_root).context("revoking trust")?,
    };
    let warnings = if matches!(command, TrustSubcmd::Status | TrustSubcmd::Grant { .. }) {
        collect_project_warnings(&report)
    } else {
        Vec::new()
    };
    let mut stopped_lsp = Vec::new();
    if matches!(command, TrustSubcmd::Revoke) {
        match reconcile_revoked_lsp(&workspace) {
            Ok(reconciled) => {
                for warning in reconciled.warnings {
                    writeln!(
                        render::err(),
                        "trust: lsp: {}",
                        rimz::packs::one_line(&warning)
                    )?;
                }
                stopped_lsp = reconciled.stopped;
                stopped_lsp.sort_by(|left, right| {
                    left.server
                        .cmp(&right.server)
                        .then_with(|| left.root.cmp(&right.root))
                });
            }
            Err(warning) => {
                writeln!(
                    render::err(),
                    "trust: lsp: {}",
                    rimz::packs::one_line(&warning)
                )?;
            }
        }
    }
    let mut rows = match folder_trust::collect(&workspace) {
        Ok(rows) => rows,
        Err(error)
            if !matches!(
                command,
                TrustSubcmd::Grant {
                    agents: Some(_),
                    ..
                }
            ) =>
        {
            writeln!(render::err(), "trust: agents: {error:#}")?;
            Vec::new()
        }
        Err(error) => return Err(error.context("resolving agent folder trust")),
    };
    if !args.json {
        print_project_report(&report, &stopped_lsp, &warnings)?;
    }
    let mut succeeded = true;
    if let TrustSubcmd::Grant { agents, .. } = command {
        if let Some(kinds) = agents {
            let selected: Vec<_> = rows
                .iter()
                .filter(|row| {
                    if kinds.is_empty() {
                        matches!(row.trust, FolderTrust::Undecided(_))
                    } else {
                        kinds.iter().any(|kind| kind == row.kind)
                    }
                })
                .collect();
            for kind in &kinds {
                if !rows.iter().any(|row| row.kind == kind) {
                    writeln!(
                        render::err(),
                        "trust: {kind}: unknown or undetected agent with folder trust"
                    )?;
                    succeeded = false;
                }
            }
            folder_trust::preview(&selected, "rimz trust grant")?;
            succeeded &= folder_trust::grant(&selected, "trust", "rimz trust grant")?;
        } else if io::stdin().is_terminal() {
            let undecided: Vec<_> = rows
                .iter()
                .filter(|row| matches!(row.trust, FolderTrust::Undecided(_)))
                .collect();
            let kinds = folder_trust::preview(&undecided, "rimz trust grant")?;
            if !kinds.is_empty()
                && super::confirm_with_default(
                    &format!("Also trust this folder for {}?", kinds.join(", ")),
                    false,
                )?
            {
                let grantable: Vec<_> = undecided
                    .into_iter()
                    .filter(|row| kinds.iter().any(|kind| kind == row.kind))
                    .collect();
                succeeded = folder_trust::grant(&grantable, "trust", "rimz trust grant")?;
            }
        } else {
            for row in &rows {
                if matches!(row.trust, FolderTrust::Undecided(_)) {
                    writeln!(
                        render::err(),
                        "trust: {} undecided; run `rimz trust grant --harness` to write it",
                        row.kind
                    )?;
                }
            }
        }
        if let Ok(fresh) = folder_trust::collect(&workspace) {
            rows = fresh;
        }
    }
    let empty_dir = match collect_empty_dir() {
        Ok(rows) => rows,
        Err(error) => {
            writeln!(render::err(), "trust: empty-dir: {error:#}")?;
            Vec::new()
        }
    };
    if args.json {
        for warning in &warnings {
            writeln!(render::err(), "warning: {warning}")?;
        }
        print_json_report(&report, &rows, &empty_dir, &stopped_lsp)?;
    } else {
        print_agent_report(&rows)?;
        print_empty_dir_report(&empty_dir, &rimz::disk::paths::empty_dir_root())?;
    }
    anyhow::ensure!(succeeded, "one or more agent folder-trust grants failed");
    Ok(())
}

fn collect_empty_dir() -> Result<Vec<rimz::agents::empty_dir::AccountRow>> {
    let machine = rimz::config::MachineConfig::load()?;
    let logins = rimz::agents::RoomLoginSet::new(
        None,
        Some(rimz::agents::LoginCatalog::from_config(&machine.accounts)?),
        rimz::agents::ambient_env(),
    );
    Ok(rimz::agents::empty_dir::rows(&logins))
}

fn grant_empty_dir(kinds: Option<&[String]>, json: bool) -> Result<()> {
    let rows = collect_empty_dir()?;
    let kinds = kinds.unwrap_or_default();
    let mut succeeded = true;
    for kind in kinds {
        if !rows.iter().any(|entry| entry.row.kind == kind) {
            writeln!(
                render::err(),
                "trust: {kind}: unknown or undetected agent with folder trust"
            )?;
            succeeded = false;
        }
    }
    let selected: Vec<_> = rows
        .iter()
        .filter(|entry| {
            if kinds.is_empty() {
                matches!(entry.row.trust, FolderTrust::Undecided(_))
            } else {
                kinds.iter().any(|kind| kind == entry.row.kind)
            }
        })
        .collect();
    folder_trust::preview_empty_dir(&selected, "rimz trust grant --empty-dir")?;
    succeeded &= folder_trust::grant_empty_dir(&selected, "trust", "rimz trust grant --empty-dir")?;
    // The bulk form skips an account it cannot grant; a kind named in `--harness` must be granted.
    succeeded &= kinds.is_empty() || !selected.iter().any(|entry| entry.exact_key);
    let rows = collect_empty_dir()?;
    if json {
        #[derive(Serialize)]
        struct EmptyDirJson {
            empty_dir: Vec<folder_trust::Row>,
        }
        render::json_pretty(&EmptyDirJson {
            empty_dir: rows.iter().map(folder_trust::Row::for_empty_dir).collect(),
        })?;
    } else {
        print_empty_dir_report(&rows, &rimz::disk::paths::empty_dir_root())?;
    }
    anyhow::ensure!(succeeded, "one or more agent folder-trust grants failed");
    Ok(())
}

#[derive(Serialize)]
struct StoppedLspJson {
    server: String,
    root: String,
}

#[derive(Serialize)]
struct ReportJson<'a> {
    agents: Vec<folder_trust::Row>,
    empty_dir: Vec<folder_trust::Row>,
    state: &'a str,
    workspace_id: &'a str,
    project_root: String,
    config_path: String,
    record_path: String,
    definitions: &'a [String],
    workflows: &'a [String],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stopped_lsp_servers: Vec<StoppedLspJson>,
    current_hash: Option<&'a str>,
    granted_hash: Option<&'a str>,
    granted_at: Option<String>,
    surface_diff: Option<&'a [SurfaceDiffEntry]>,
}

fn reconcile_revoked_lsp(
    workspace: &rimz::ResolvedWorkspace,
) -> std::result::Result<rimz::lsp::reconcile::Report, String> {
    let machine = rimz::config::MachineConfig::load().map_err(|error| format!("{error:#}"))?;
    let effective = rimz::config::effective::load(&machine, workspace.launch_repo_root())
        .map_err(|error| format!("{error:#}"))?;
    rimz::lsp::reconcile::run(
        rimz::lsp::reconcile::Scope::Project {
            project: workspace.launch_repo_root(),
            checkout: &workspace.worktree_root,
        },
        &effective.lsp_servers,
        &effective.untrusted_lsp_servers,
    )
    .map_err(|error| error.to_string())
}

fn print_json_report(
    report: &TrustReport,
    rows: &[rimz::agents::FolderTrustRow],
    empty_dir: &[rimz::agents::empty_dir::AccountRow],
    stopped_lsp: &[rimz::lsp::reconcile::ReconciledBroker],
) -> Result<()> {
    render::json_pretty(&ReportJson {
        agents: rows.iter().map(folder_trust::Row::from).collect(),
        empty_dir: empty_dir
            .iter()
            .map(folder_trust::Row::for_empty_dir)
            .collect(),
        state: report.state.as_str(),
        workspace_id: report.workspace_id.as_str(),
        project_root: report.project_root.display().to_string(),
        config_path: report.config_path.display().to_string(),
        record_path: report.record_path.display().to_string(),
        definitions: &report.definitions,
        workflows: &report.workflows,
        stopped_lsp_servers: stopped_lsp
            .iter()
            .map(|broker| StoppedLspJson {
                server: broker.server.clone(),
                root: broker.root.display().to_string(),
            })
            .collect(),
        current_hash: report.current_hash.as_deref(),
        granted_hash: report.granted_hash.as_deref(),
        granted_at: report.granted_at.map(|t| t.to_string()),
        surface_diff: report.surface_diff.as_deref(),
    })
}

fn print_project_report(
    report: &TrustReport,
    stopped_lsp: &[rimz::lsp::reconcile::ReconciledBroker],
    warnings: &[String],
) -> Result<()> {
    let mut out = render::out();
    writeln!(
        out,
        "{} {}",
        render::paint(render::palette::muted(), "trust:"),
        render::paint(
            render::status::trust(report.state),
            trust_banner(report.state)
        ),
    )?;
    let mut kv = render::KeyVals::new().indent(2);
    kv.push(
        "workspace id",
        render::cell(report.workspace_id.as_str()).fg(render::palette::accent()),
    );
    kv.push(
        "project root",
        render::cell(report.project_root.display().to_string()),
    );
    if report.config_path.exists() {
        kv.push(
            "config path",
            render::cell(report.config_path.display().to_string()),
        );
    }
    kv.push(
        "record path",
        render::cell(report.record_path.display().to_string()),
    );
    if !report.definitions.is_empty() {
        kv.push(
            "definitions",
            render::cell(render::one_line_list(&report.definitions)),
        );
    }
    if !report.workflows.is_empty() {
        kv.push(
            "workflows",
            render::cell(render::one_line_list(&report.workflows)),
        );
    }
    if !stopped_lsp.is_empty() {
        let project_root = std::fs::canonicalize(&report.project_root)
            .unwrap_or_else(|_| report.project_root.clone());
        let names = stopped_lsp
            .iter()
            .map(|broker| {
                let server = rimz::packs::one_line(&broker.server);
                if broker.root == project_root {
                    server
                } else {
                    format!(
                        "{server} ({})",
                        rimz::packs::one_line(&broker.root.display().to_string())
                    )
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        kv.push("stopped lsp", render::cell(names));
    }
    if let Some(hash) = &report.current_hash {
        kv.push(
            "current hash",
            render::cell(hash.as_str()).fg(render::palette::body()),
        );
    }
    if let Some(hash) = &report.granted_hash {
        kv.push(
            "granted hash",
            render::cell(hash.as_str()).fg(render::palette::body()),
        );
    }
    if let Some(at) = report.granted_at {
        kv.push("granted at", render::cell(at.to_string()));
    }
    kv.render(&mut out)?;
    render_surface_diff(
        &mut out,
        report.surface_diff.as_deref(),
        render::terminal_columns(100),
    )?;
    if !warnings.is_empty() {
        writeln!(out, "  warnings:")?;
        for warning in warnings {
            writeln!(
                out,
                "    {} {warning}",
                render::paint(render::palette::warn(), "!"),
            )?;
        }
    }
    Ok(())
}

fn collect_project_warnings(report: &TrustReport) -> Vec<String> {
    let mut warnings = Vec::new();
    for notice in rimz::config::project_key_notices(&report.project_root) {
        warnings.push(notice.to_string());
    }
    let task_failures = rimz::config::effective::project_task_failures(
        &report.project_root,
        &rimz::disk::paths::rimz_home(),
    );
    if let Some(detail) = task_failures.load_error {
        warnings.push(format!("tasks: {detail}"));
    }
    for (name, reason) in task_failures.refused_rows {
        warnings.push(format!(
            "task `{}` refused: {reason}",
            rimz::packs::one_line(&name),
        ));
    }
    for file in &report.unreadable_files {
        warnings.push(file.to_string());
    }
    warnings
}

fn trust_banner(state: TrustState) -> &'static str {
    match state {
        TrustState::NoConfig => "no project config",
        TrustState::Untrusted => "untrusted",
        TrustState::Trusted => "trusted",
        TrustState::Stale => "stale — executable surface changed since last grant",
    }
}

fn print_agent_report(rows: &[rimz::agents::FolderTrustRow]) -> Result<()> {
    let mut out = render::out();
    writeln!(out, "  agents:")?;
    for row in rows {
        print_folder_trust_row(&mut out, row, |gap| gap.fix(row.kind, "rimz trust grant"))?;
    }
    Ok(())
}

fn print_empty_dir_report(
    rows: &[rimz::agents::empty_dir::AccountRow],
    folder: &Path,
) -> Result<()> {
    let mut out = render::out();
    writeln!(out, "  empty-dir:")?;
    writeln!(out, "    folder: {}", folder.display())?;
    for entry in rows {
        print_folder_trust_row(&mut out, &entry.row, |gap| entry.empty_dir_fix(gap))?;
    }
    Ok(())
}

fn print_folder_trust_row(
    out: &mut impl Write,
    row: &rimz::agents::FolderTrustRow,
    fix: impl FnOnce(&rimz::agents::FolderTrustGap) -> String,
) -> io::Result<()> {
    let state = match &row.trust {
        FolderTrust::Decided => "decided".to_owned(),
        FolderTrust::Restricted { .. } => format!(
            "restricted (saved untrusted) → {}",
            FolderTrust::RESTRICTED_FIX
        ),
        FolderTrust::Undecided(gap) => format!("undecided → {}", fix(gap)),
    };
    writeln!(
        out,
        "    {} ({})  {state}",
        render::paint(render::palette::identity(row.kind), row.kind),
        row.login
    )
}

/// Re-pin trust after a project mutation this command performed itself.
/// Returns true when the pre-mutation state proves the delta is the user's own
/// edit and the grant was re-pinned; false leaves review to the caller.
pub(crate) fn regrant_own_mutation(project_root: &Path, pre_state: TrustState) -> Result<bool> {
    if !matches!(pre_state, TrustState::Trusted | TrustState::NoConfig) {
        return Ok(false);
    }
    let granted = trust::grant(project_root).context("re-pinning project trust")?;
    Ok(granted.state == TrustState::Trusted)
}

/// Show the executable-surface change on stderr and offer to grant it inline.
/// Returns whether the project is trusted when the offer finishes.
pub(crate) fn offer_inline_grant(project_root: &Path, question: &str) -> Result<bool> {
    let report = trust::status(project_root).context("reading trust state")?;
    let mut out = render::err();
    writeln!(
        out,
        "{} {}",
        render::paint(render::palette::muted(), "trust:"),
        render::paint(
            render::status::trust(report.state),
            trust_banner(report.state)
        ),
    )?;
    if report.config_path.exists() {
        writeln!(
            out,
            "  config: {}",
            render::home_relative(&report.config_path.display().to_string())
        )?;
    }
    if !report.definitions.is_empty() {
        writeln!(
            out,
            "  definitions: {}",
            render::one_line_list(&report.definitions)
        )?;
    }
    if !report.workflows.is_empty() {
        writeln!(
            out,
            "  workflows: {}",
            render::one_line_list(&report.workflows)
        )?;
    }
    render_surface_diff(
        &mut out,
        report.surface_diff.as_deref(),
        render::terminal_columns(100),
    )?;
    drop(out);

    if report.state == TrustState::Trusted {
        return Ok(true);
    }
    if report.state == TrustState::NoConfig || !crate::cli::confirm(question)? {
        return Ok(false);
    }

    let granted = trust::grant(project_root).context("granting trust")?;
    if granted.state != TrustState::Trusted {
        return Ok(false);
    }
    writeln!(
        render::err(),
        "{} {}",
        render::paint(render::palette::muted(), "trust:"),
        render::paint(render::status::trust(granted.state), "granted"),
    )?;
    Ok(true)
}

fn render_surface_diff(
    out: &mut impl Write,
    entries: Option<&[SurfaceDiffEntry]>,
    width: usize,
) -> io::Result<()> {
    let Some(entries) = entries else {
        return Ok(());
    };
    writeln!(
        out,
        "  {}",
        render::paint(render::palette::muted(), "surface diff:")
    )?;
    if entries.is_empty() {
        writeln!(out, "    no field changes")
    } else {
        for entry in entries {
            let path = rimz::packs::one_line(&format_diff_path(&entry.path));
            match entry.kind {
                SurfaceDiffKind::Added => {
                    writeln!(
                        out,
                        "    {}",
                        render::paint(render::palette::good(), &format!("+ {path}"))
                    )?;
                    write_block(
                        out,
                        '+',
                        render::palette::good(),
                        &[Span::plain(format_diff_value(entry.current.as_ref()))],
                        width,
                    )?;
                }
                SurfaceDiffKind::Removed => {
                    writeln!(
                        out,
                        "    {}",
                        render::paint(render::palette::alarm(), &format!("- {path}"))
                    )?;
                    write_block(
                        out,
                        '-',
                        render::palette::alarm(),
                        &[Span::plain(format_diff_value(entry.granted.as_ref()))],
                        width,
                    )?;
                }
                SurfaceDiffKind::Changed => {
                    writeln!(
                        out,
                        "    {} {}",
                        render::paint(render::palette::warn(), "~"),
                        render::paint(render::palette::body().bold(), &path)
                    )?;
                    if let (
                        Some(serde_json::Value::String(granted)),
                        Some(serde_json::Value::String(current)),
                    ) = (entry.granted.as_ref(), entry.current.as_ref())
                    {
                        let (granted, current) = word_diff_spans(granted, current);
                        write_block(out, '-', render::palette::alarm(), &granted, width)?;
                        write_block(out, '+', render::palette::good(), &current, width)?;
                    } else {
                        write_block(
                            out,
                            '-',
                            render::palette::alarm(),
                            &[Span::plain(format_diff_value(entry.granted.as_ref()))],
                            width,
                        )?;
                        write_block(
                            out,
                            '+',
                            render::palette::good(),
                            &[Span::plain(format_diff_value(entry.current.as_ref()))],
                            width,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    text: String,
    emphasized: bool,
}

impl Span {
    fn plain(text: String) -> Self {
        Self {
            text,
            emphasized: false,
        }
    }
}

fn push_span(spans: &mut Vec<Span>, text: &str, emphasized: bool) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.emphasized == emphasized
    {
        last.text.push_str(text);
    } else {
        spans.push(Span {
            text: text.to_owned(),
            emphasized,
        });
    }
}

fn word_diff_spans(old: &str, new: &str) -> (Vec<Span>, Vec<Span>) {
    let diff = TextDiff::from_unicode_words(old, new);
    let mut old_spans = Vec::new();
    let mut new_spans = Vec::new();
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => {
                push_span(&mut old_spans, change.value(), false);
                push_span(&mut new_spans, change.value(), false);
            }
            ChangeTag::Delete => push_span(&mut old_spans, change.value(), true),
            ChangeTag::Insert => push_span(&mut new_spans, change.value(), true),
        }
    }
    (old_spans, new_spans)
}

enum BlockToken {
    Word(Vec<Span>),
    Break,
}

fn block_tokens(spans: &[Span]) -> Vec<BlockToken> {
    let mut tokens = Vec::new();
    let mut word = Vec::new();
    for span in spans {
        for ch in span.text.chars() {
            if ch == '\n' {
                if !word.is_empty() {
                    tokens.push(BlockToken::Word(std::mem::take(&mut word)));
                }
                tokens.push(BlockToken::Break);
            } else if ch.is_whitespace() {
                if !word.is_empty() {
                    tokens.push(BlockToken::Word(std::mem::take(&mut word)));
                }
            } else {
                // Diff values are repository text, so no character but a line break reaches
                // the terminal raw.
                let shown = rimz::packs::one_line(ch.encode_utf8(&mut [0; 4]));
                if let Some(last) = word.last_mut()
                    && last.emphasized == span.emphasized
                {
                    last.text.push_str(&shown);
                } else {
                    word.push(Span {
                        text: shown,
                        emphasized: span.emphasized,
                    });
                }
            }
        }
    }
    if !word.is_empty() {
        tokens.push(BlockToken::Word(word));
    }
    tokens
}

fn push_word(
    lines: &mut Vec<Vec<Span>>,
    line: &mut Vec<Span>,
    line_width: &mut usize,
    word: Vec<Span>,
    content_width: usize,
) {
    let word_width = word.iter().map(|span| span.text.width()).sum::<usize>();
    if !line.is_empty() && *line_width + 1 + word_width <= content_width {
        push_span(line, " ", false);
        *line_width += 1;
    } else if !line.is_empty() {
        lines.push(std::mem::take(line));
        *line_width = 0;
    }

    for span in word {
        for ch in span.text.chars() {
            let char_width = ch.width().unwrap_or(0);
            if !line.is_empty() && *line_width + char_width > content_width {
                lines.push(std::mem::take(line));
                *line_width = 0;
            }
            if let Some(last) = line.last_mut()
                && last.emphasized == span.emphasized
            {
                last.text.push(ch);
            } else {
                line.push(Span {
                    text: ch.to_string(),
                    emphasized: span.emphasized,
                });
            }
            *line_width += char_width;
        }
    }
}

fn wrap_block(spans: &[Span], content_width: usize) -> Vec<Vec<Span>> {
    let mut lines = Vec::new();
    let mut line = Vec::new();
    let mut line_width = 0;
    let mut ended_with_break = false;
    for token in block_tokens(spans) {
        match token {
            BlockToken::Word(word) => {
                push_word(&mut lines, &mut line, &mut line_width, word, content_width);
                ended_with_break = false;
            }
            BlockToken::Break => {
                lines.push(std::mem::take(&mut line));
                line_width = 0;
                ended_with_break = true;
            }
        }
    }
    if !ended_with_break || lines.is_empty() {
        lines.push(line);
    }
    lines
}

fn write_block(
    out: &mut impl Write,
    sigil: char,
    style: anstyle::Style,
    spans: &[Span],
    width: usize,
) -> io::Result<()> {
    const FIRST_PREFIX: &str = "      - ";
    const CONTINUATION_PREFIX: &str = "        ";
    let content_width = width.saturating_sub(FIRST_PREFIX.width()).max(1);
    for (index, line) in wrap_block(spans, content_width).into_iter().enumerate() {
        if index == 0 {
            write!(out, "      {}", render::paint(style, &format!("{sigil} ")))?;
        } else {
            write!(out, "{CONTINUATION_PREFIX}")?;
        }
        for span in line {
            let span_style = if span.emphasized { style.bold() } else { style };
            write!(out, "{}", render::paint(span_style, &span.text))?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn format_diff_path(path: &[String]) -> String {
    let mut rendered = String::new();
    for segment in path {
        if segment.starts_with('[') {
            rendered.push_str(segment);
        } else {
            if !rendered.is_empty() {
                rendered.push('.');
            }
            rendered.push_str(segment);
        }
    }
    if rendered.is_empty() {
        "(root)".to_owned()
    } else {
        rendered
    }
}

fn format_diff_value(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(value)) => value.clone(),
        Some(value) => serde_json::to_string(value).expect("diff value serializes"),
        None => "null".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_stripped(entries: &[SurfaceDiffEntry], width: usize) -> String {
        let mut out = anstream::StripStream::new(Vec::new());
        render_surface_diff(&mut out, Some(entries), width).expect("render surface diff");
        String::from_utf8(out.into_inner()).expect("utf-8")
    }

    fn changed_string(old: &str, new: &str) -> SurfaceDiffEntry {
        SurfaceDiffEntry {
            kind: SurfaceDiffKind::Changed,
            path: vec!["tasks".to_owned(), "[2]".to_owned(), "prompt".to_owned()],
            granted: Some(serde_json::json!(old)),
            current: Some(serde_json::json!(new)),
        }
    }

    #[test]
    fn changed_string_renders_path_and_raw_value_blocks() {
        let entry = changed_string("Repair the old prompt.", "Repair the new prompt.");
        let rendered = render_stripped(&[entry], 100);

        assert!(rendered.contains("    ~ tasks[2].prompt\n"));
        assert!(rendered.contains("      - Repair the old prompt.\n"));
        assert!(rendered.contains("      + Repair the new prompt.\n"));
    }

    #[test]
    fn value_blocks_wrap_to_width_with_a_hanging_indent() {
        let entry = changed_string(
            "Repair the scheduled repository sync and rerun every required check.",
            "Repair the scheduled repository sync, preserve intent, and rerun every required check.",
        );
        let rendered = render_stripped(&[entry], 32);

        assert!(
            rendered.lines().all(|line| line.width() <= 32),
            "rendered lines stay within the requested width:\n{rendered}"
        );
        assert!(
            rendered.lines().any(|line| line.starts_with("        ")),
            "wrapped lines carry the hanging indent:\n{rendered}"
        );

        let mut out = anstream::StripStream::new(Vec::new());
        write_block(
            &mut out,
            '-',
            render::palette::alarm(),
            &[Span::plain("first line\nsecond line".to_owned())],
            32,
        )
        .expect("render multiline block");
        let multiline = String::from_utf8(out.into_inner()).expect("utf-8");
        assert_eq!(multiline, "      - first line\n        second line\n");
    }

    #[test]
    fn word_changes_are_bold_without_emphasizing_the_shared_prefix() {
        let entry = changed_string("shared old tail", "shared new tail");
        let mut out = Vec::new();
        render_surface_diff(&mut out, Some(&[entry]), 100).expect("render styled diff");
        let rendered = String::from_utf8(out).expect("utf-8");

        assert!(rendered.contains(&render::paint(render::palette::alarm(), "shared ")));
        assert!(rendered.contains(&render::paint(render::palette::alarm().bold(), "old")));
        assert!(rendered.contains(&render::paint(render::palette::good().bold(), "new")));
        assert!(!rendered.contains(&render::paint(render::palette::alarm().bold(), "shared ")));
    }

    #[test]
    fn added_removed_and_non_string_values_use_diff_blocks() {
        let entries = [
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Added,
                path: vec!["tasks".to_owned(), "[1]".to_owned(), "prompt".to_owned()],
                granted: None,
                current: Some(serde_json::json!("new task")),
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Removed,
                path: vec!["env".to_owned(), "OLD".to_owned()],
                granted: Some(serde_json::json!({"enabled": false})),
                current: None,
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Changed,
                path: vec!["hooks".to_owned(), "[0]".to_owned(), "args".to_owned()],
                granted: Some(serde_json::json!(["old", 1])),
                current: Some(serde_json::json!(["new", 2])),
            },
        ];
        let rendered = render_stripped(&entries, 100);

        assert!(rendered.contains("    + tasks[1].prompt\n      + new task\n"));
        assert!(rendered.contains("    - env.OLD\n      - {\"enabled\":false}\n"));
        assert!(rendered.contains("    ~ hooks[0].args\n      - [\"old\",1]\n"));
        assert!(rendered.contains("      + [\"new\",2]\n"));
    }

    #[test]
    fn value_blocks_escape_repository_controls_and_keep_line_breaks() {
        let entries = [
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Changed,
                path: vec![
                    "lsp_servers".to_owned(),
                    "[0]".to_owned(),
                    "name".to_owned(),
                ],
                granted: Some(serde_json::json!("rust")),
                current: Some(serde_json::json!("\u{1b}]0;pwned\u{7}x")),
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Added,
                path: vec!["env".to_owned(), "K\u{1b}[2J".to_owned()],
                granted: None,
                current: Some(serde_json::json!("first\u{9b}line\nsecond line")),
            },
        ];
        assert_eq!(
            render_stripped(&entries, 100),
            concat!(
                "  surface diff:\n",
                "    ~ lsp_servers[0].name\n",
                "      - rust\n",
                r"      + \u{1b}]0;pwned\u{7}x",
                "\n",
                r"    + env.K\u{1b}[2J",
                "\n",
                r"      + first\u{9b}line",
                "\n",
                "        second line\n",
            )
        );
    }

    #[test]
    fn empty_surface_diff_reports_no_field_changes() {
        assert_eq!(
            render_stripped(&[], 100),
            "  surface diff:\n    no field changes\n"
        );
    }
}
