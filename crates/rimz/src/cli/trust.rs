use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde::Serialize;
use similar::{ChangeTag, TextDiff};
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::usage::UsageError;
use super::{GlobalFlags, folder_trust};
use crate::cli::render;
use rimz::agents::FolderTrust;
use rimz::trust::{
    self, ItemDiff, ItemId, ItemKind, ItemPrivilege, ItemReport, ItemState, SurfaceDiffEntry,
    SurfaceDiffKind, TrustOffer, TrustReport, WorkflowFileDiff,
};
use rimz::workspace::WorkspaceResolver;

#[derive(Debug, Args)]
pub struct TrustArgs {
    #[command(subcommand)]
    command: Option<TrustSubcmd>,
    /// Emit JSON instead of the human-readable summary.
    #[arg(long, global = true)]
    json: bool,
}

#[cfg(test)]
impl TrustArgs {
    pub(super) fn grant_selector_and_harness(&self) -> Option<(Option<&str>, Option<&[String]>)> {
        match self.command.as_ref()? {
            TrustSubcmd::Grant {
                selector, agents, ..
            } => Some((selector.as_deref(), agents.as_deref())),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct RetiredAgentsFlagErr;

impl std::fmt::Display for RetiredAgentsFlagErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("`--agents` was replaced by `--harness`")
    }
}

impl std::error::Error for RetiredAgentsFlagErr {}

fn parse_retired_agents_flag(_raw: &str) -> std::result::Result<String, RetiredAgentsFlagErr> {
    Err(RetiredAgentsFlagErr)
}

#[derive(Debug, Subcommand)]
enum TrustSubcmd {
    /// Show the trust state for the current workspace and its items.
    Status,
    /// Grant trust for all pending project items, or for one item.
    Grant {
        /// Optional item selector (`<kind>:<name>`) to grant by itself.
        #[arg(value_name = "ITEM", conflicts_with = "empty_dir")]
        selector: Option<String>,
        /// Grant only machine-wide empty-directory folder trust at the empty root, skipping wider
        /// keys and not changing project trust.
        #[arg(long)]
        empty_dir: bool,
        /// Also grant folder trust for detected harnesses (all, or selected).
        #[arg(
            id = "harness",
            long = "harness",
            value_name = "HARNESS",
            num_args = 0..=1,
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
    /// Revoke trust for all project items, or for one item.
    Revoke {
        /// Optional item selector (`<kind>:<name>`) to revoke by itself.
        #[arg(value_name = "ITEM")]
        selector: Option<String>,
    },
}

fn parse_selector(raw: Option<&str>) -> Result<Option<ItemId>> {
    match raw {
        Some(text) => text
            .parse::<ItemId>()
            .map(Some)
            .map_err(|err| UsageError::new(err.to_string()).into()),
        None => Ok(None),
    }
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
    let parsed_selector = match &command {
        TrustSubcmd::Status => None,
        TrustSubcmd::Grant { selector, .. } | TrustSubcmd::Revoke { selector } => {
            parse_selector(selector.as_deref())?
        }
    };
    let workspace = WorkspaceResolver::resolve(".", globals.root.clone())
        .context("resolving current workspace")?;
    if let TrustSubcmd::Grant {
        agents: Some(kinds),
        ..
    } = &command
    {
        validate_harness_kinds_before_grant(&workspace, kinds, parsed_selector.as_ref())?;
    }
    let mut legacy_notice = false;
    let is_grant = matches!(command, TrustSubcmd::Grant { .. });
    let report = match (&command, parsed_selector.as_ref()) {
        (TrustSubcmd::Status, _) => {
            let report = trust::status(&workspace.project_root).context("reading trust state")?;
            if report.legacy_notice_due {
                legacy_notice = trust::consume_legacy_notice(&workspace.project_root)
                    .context("clearing legacy trust record")?;
            }
            report
        }
        (TrustSubcmd::Grant { .. }, Some(item_id)) => {
            trust::grant_item(&workspace.project_root, item_id).context("granting item trust")?
        }
        (TrustSubcmd::Grant { .. }, None) => {
            trust::grant(&workspace.project_root).context("granting trust")?
        }
        (TrustSubcmd::Revoke { .. }, Some(item_id)) => {
            trust::revoke_item(&workspace.project_root, item_id).context("revoking item trust")?
        }
        (TrustSubcmd::Revoke { .. }, None) => {
            trust::revoke(&workspace.project_root).context("revoking trust")?
        }
    };
    let outcome: Result<()> = (|| {
        let mut warnings = collect_project_warnings(&report, legacy_notice);
        let mut stopped_lsp = Vec::new();
        if matches!(command, TrustSubcmd::Revoke { .. }) {
            match reconcile_revoked_lsp(&workspace) {
                Ok(reconciled) => {
                    for warning in reconciled.warnings {
                        let line = format!("trust: lsp: {}", rimz::packs::one_line(&warning));
                        if !args.json {
                            writeln!(render::err(), "{line}")?;
                        }
                        push_unique_warning(&mut warnings, line);
                    }
                    stopped_lsp = reconciled.stopped;
                    stopped_lsp.sort_by(|left, right| {
                        left.server
                            .cmp(&right.server)
                            .then_with(|| left.root.cmp(&right.root))
                    });
                }
                Err(warning) => {
                    let line = format!("trust: lsp: {}", rimz::packs::one_line(&warning));
                    if !args.json {
                        writeln!(render::err(), "{line}")?;
                    }
                    push_unique_warning(&mut warnings, line);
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
                folder_trust::preview(&selected)?;
                succeeded &= folder_trust::grant(&selected, "trust", "rimz trust grant")?;
            } else if io::stdin().is_terminal() {
                let undecided: Vec<_> = rows
                    .iter()
                    .filter(|row| matches!(row.trust, FolderTrust::Undecided(_)))
                    .collect();
                let kinds = folder_trust::preview(&undecided)?;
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
            print_json_report(
                &report,
                &rows,
                &empty_dir,
                &stopped_lsp,
                &warnings,
                is_grant,
            )?;
        } else {
            print_agent_report(&rows)?;
            print_empty_dir_report(&empty_dir, &rimz::disk::paths::empty_dir_root())?;
        }
        if is_grant {
            render::out().flush()?;
        }
        anyhow::ensure!(succeeded, "one or more agent folder-trust grants failed");
        Ok(())
    })();
    if is_grant {
        let _ = render::out().flush();
        if let Err(error) = trust::clear_folder_trust_dismissal(&workspace.project_root) {
            let _ = writeln!(
                render::err(),
                "warning: clearing folder-trust decline: {error}"
            );
        }
    }
    outcome
}

fn validate_harness_kinds_before_grant(
    workspace: &rimz::ResolvedWorkspace,
    kinds: &[String],
    selector: Option<&ItemId>,
) -> Result<()> {
    let pre_rows = folder_trust::collect(workspace).context("resolving agent folder trust")?;
    if kinds.is_empty() {
        return Ok(());
    }
    let missing: Vec<&str> = kinds
        .iter()
        .map(String::as_str)
        .filter(|kind| !pre_rows.iter().any(|row| row.kind == *kind))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let pending_accounts: std::collections::BTreeSet<String> =
        trust::status(&workspace.project_root)
            .ok()
            .into_iter()
            .flat_map(|report| report.items)
            .filter(|item| {
                item.id.kind == ItemKind::Account
                    && matches!(item.state, ItemState::New | ItemState::Changed)
                    && selector.is_none_or(|target| target == &item.id)
            })
            .map(|item| item.id.name)
            .collect();
    let native_rows = (!pending_accounts.is_empty()).then(|| {
        rimz::agents::folder_trust_rows(
            &rimz::agents::RoomLoginSet::native(),
            &workspace.worktree_root,
            workspace.launch_repo_root(),
        )
    });
    let mut unknown = false;
    for kind in missing {
        let pending_detected = pending_accounts.contains(kind)
            && native_rows
                .as_ref()
                .is_some_and(|rows| rows.iter().any(|row| row.kind == kind));
        if !pending_detected {
            writeln!(
                render::err(),
                "trust: {kind}: unknown or undetected agent with folder trust"
            )?;
            unknown = true;
        }
    }
    anyhow::ensure!(!unknown, "one or more agent folder-trust grants failed");
    Ok(())
}

fn collect_empty_dir() -> Result<Vec<rimz::agents::empty_dir::AccountRow>> {
    let machine = rimz::config::MachineConfig::load()?;
    let logins = rimz::agents::RoomLoginSet::new(
        None,
        Some(rimz::agents::LoginCatalog::from_config(&machine.accounts)?),
        rimz::agents::ambient_env(),
    );
    Ok(rimz::agents::empty_dir::rows(&logins, &machine))
}

fn grant_empty_dir(kinds: Option<&[String]>, json: bool) -> Result<()> {
    let rows = collect_empty_dir()?;
    let kinds = kinds.unwrap_or_default();
    let mut unknown = false;
    for kind in kinds {
        if !rows.iter().any(|entry| entry.row.kind == kind) {
            writeln!(
                render::err(),
                "trust: {kind}: unknown or undetected agent with folder trust"
            )?;
            unknown = true;
        }
    }
    anyhow::ensure!(!unknown, "one or more agent folder-trust grants failed");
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
    let is_wider = |entry: &&rimz::agents::empty_dir::AccountRow| {
        matches!(
            entry.scope,
            rimz::agents::empty_dir::GrantScope::WiderKey { .. }
        )
    };
    let has_wider = selected.iter().any(is_wider);
    let mut succeeded = true;
    if !kinds.is_empty() && has_wider {
        folder_trust::write_empty_dir_refusals(&selected, "trust")?;
        succeeded = false;
    } else {
        folder_trust::preview_empty_dir(&selected)?;
        succeeded &=
            folder_trust::grant_empty_dir(&selected, "trust", "rimz trust grant --empty-dir")?;
        let all_wider = !selected.is_empty() && selected.iter().all(is_wider);
        succeeded &= !all_wider;
        succeeded &= kinds.is_empty()
            || !selected
                .iter()
                .any(|entry| entry.scope == rimz::agents::empty_dir::GrantScope::ExactKey);
    }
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
struct ItemReportJson<'a> {
    id: String,
    kind: ItemKind,
    name: &'a str,
    state: ItemState,
    current_digest: Option<&'a str>,
    granted_digest: Option<&'a str>,
    granted_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diff: Option<&'a ItemDiff>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    privilege: Option<&'a ItemPrivilege>,
}

#[derive(Serialize)]
struct ReportJson<'a> {
    agents: Vec<folder_trust::Row>,
    empty_dir: Vec<folder_trust::Row>,
    workspace_id: &'a str,
    project_root: String,
    config_path: String,
    record_dir: String,
    definitions: &'a [String],
    workflows: &'a [String],
    items: Vec<ItemReportJson<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    granted_items: Option<Vec<ItemReportJson<'a>>>,
    warnings: &'a [String],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stopped_lsp_servers: Vec<StoppedLspJson>,
    granted_at: Option<String>,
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
        &effective.held_lsp_servers,
    )
    .map_err(|error| error.to_string())
}

fn print_json_report(
    report: &TrustReport,
    rows: &[rimz::agents::FolderTrustRow],
    empty_dir: &[rimz::agents::empty_dir::AccountRow],
    stopped_lsp: &[rimz::lsp::reconcile::ReconciledBroker],
    warnings: &[String],
    include_granted_items: bool,
) -> Result<()> {
    fn to_json(item: &ItemReport) -> ItemReportJson<'_> {
        ItemReportJson {
            id: item.id.selector(),
            kind: item.id.kind,
            name: item.id.name.as_str(),
            state: item.state,
            current_digest: item.current_digest.as_deref(),
            granted_digest: item.granted_digest.as_deref(),
            granted_at: item.granted_at.map(|t| t.to_string()),
            diff: item.diff.as_ref(),
            reason: item.reason.as_deref(),
            privilege: item.privilege.as_ref(),
        }
    }
    let items = report.items.iter().map(to_json).collect();
    let granted_items =
        include_granted_items.then(|| report.granted_items.iter().map(to_json).collect());
    render::json_pretty(&ReportJson {
        agents: rows.iter().map(folder_trust::Row::from).collect(),
        empty_dir: empty_dir
            .iter()
            .map(folder_trust::Row::for_empty_dir)
            .collect(),
        workspace_id: report.workspace_id.as_str(),
        project_root: report.project_root.display().to_string(),
        config_path: report.config_path.display().to_string(),
        record_dir: report.record_dir.display().to_string(),
        definitions: &report.definitions,
        workflows: &report.workflows,
        items,
        granted_items,
        warnings,
        stopped_lsp_servers: stopped_lsp
            .iter()
            .map(|broker| StoppedLspJson {
                server: broker.server.clone(),
                root: broker.root.display().to_string(),
            })
            .collect(),
        granted_at: report.granted_at.map(|t| t.to_string()),
    })
}

fn print_project_report(
    report: &TrustReport,
    stopped_lsp: &[rimz::lsp::reconcile::ReconciledBroker],
    warnings: &[String],
) -> Result<()> {
    let mut out = render::out();
    let (banner, style) = trust_banner(report);
    writeln!(
        out,
        "{} {}",
        render::paint(render::palette::muted(), "trust:"),
        render::paint(style, &banner),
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
        "record dir",
        render::cell(report.record_dir.display().to_string()),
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
    if let Some(at) = report.granted_at {
        kv.push("granted at", render::cell(at.to_string()));
    }
    kv.render(&mut out)?;
    let width = render::terminal_columns(100);
    render_items(&mut out, "granted", &report.granted_items, width)?;
    render_items(&mut out, "items", &report.items, width)?;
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

pub(crate) fn render_items(
    out: &mut impl Write,
    heading: &str,
    items: &[ItemReport],
    width: usize,
) -> io::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    writeln!(
        out,
        "  {}:",
        render::paint(render::palette::muted(), heading)
    )?;
    for item in items {
        let selector = item.id.display_escaped();
        let state = render::paint(render::status::trust_item(item.state), item.state.as_str());
        if let Some(reason) = &item.reason {
            writeln!(
                out,
                "    {selector}  {state} — {}",
                rimz::packs::one_line(reason),
            )?;
        } else {
            writeln!(out, "    {selector}  {state}")?;
        }
        if let Some(privilege) = &item.privilege {
            render_item_privilege(out, privilege)?;
        }
        if let Some(diff) = &item.diff {
            render_item_diff(out, diff, width)?;
        }
    }
    Ok(())
}

fn render_item_privilege(out: &mut impl Write, privilege: &ItemPrivilege) -> io::Result<()> {
    match privilege {
        ItemPrivilege::Profile(profile) => render_profile_privilege(out, "      ", profile),
        ItemPrivilege::Team { seats, commands } => {
            for seat in seats {
                render_team_seat_privilege(out, "      ", seat)?;
            }
            for command in commands {
                writeln!(out, "      command: {}", format_argv(command))?;
            }
            Ok(())
        }
        ItemPrivilege::Trait { summary } => {
            writeln!(out, "      {}", rimz::packs::one_line(summary))
        }
        ItemPrivilege::Workflow {
            script,
            embedded_profiles,
        } => {
            writeln!(out, "      script: {}", rimz::packs::one_line(script))?;
            for embedded in embedded_profiles {
                let scope = rimz::packs::one_line(&embedded.scope);
                let name = rimz::packs::one_line(&embedded.name);
                if let Some(priv_) = &embedded.privilege {
                    writeln!(out, "      embedded {scope} {name}:")?;
                    render_profile_privilege(out, "        ", priv_)?;
                } else if let Some(reason) = &embedded.uncomputed_reason {
                    writeln!(
                        out,
                        "      embedded {scope} {name}: {} — {}",
                        render::paint(render::palette::warn(), "cannot compute"),
                        rimz::packs::one_line(reason),
                    )?;
                }
            }
            Ok(())
        }
        ItemPrivilege::Task(task) => {
            if !task.command.is_empty() {
                writeln!(out, "      command: {}", format_argv(&task.command))?;
            } else if task.launch_kind == "workflow" {
                let target = task
                    .target
                    .as_deref()
                    .map(rimz::packs::one_line)
                    .unwrap_or_default();
                let origin = task
                    .workflow_origin
                    .as_deref()
                    .map(rimz::packs::one_line)
                    .unwrap_or_else(|| "unknown".to_owned());
                let tail = format_tail_flags(&task.tail_flags);
                if tail.is_empty() {
                    writeln!(out, "      workflow {target} ({origin})")?;
                } else {
                    writeln!(out, "      workflow {target} ({origin}; {tail})")?;
                }
            } else if task.launch_kind == "deliver" {
                let target = task
                    .target
                    .as_deref()
                    .map(rimz::packs::one_line)
                    .unwrap_or_default();
                writeln!(out, "      deliver to {target}")?;
            } else {
                let kind = rimz::packs::one_line(&task.launch_kind);
                let target = task
                    .target
                    .as_deref()
                    .map(rimz::packs::one_line)
                    .unwrap_or_default();
                let tail = format_tail_flags(&task.tail_flags);
                if tail.is_empty() {
                    writeln!(out, "      launch {kind} {target}")?;
                } else {
                    writeln!(out, "      launch {kind} {target} ({tail})")?;
                }
                for seat in &task.seats {
                    render_team_seat_privilege(out, "        ", seat)?;
                }
                for command in &task.commands {
                    writeln!(out, "        command: {}", format_argv(command))?;
                }
            }
            Ok(())
        }
        ItemPrivilege::Lsp { command } => {
            writeln!(out, "      command: {}", format_argv(command))
        }
        ItemPrivilege::Env {
            agent_kind,
            env_keys,
        } => {
            let kind = rimz::packs::one_line(agent_kind);
            let keys = env_keys
                .iter()
                .map(|k| rimz::packs::one_line(k))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(out, "      {kind} env keys: {keys}")
        }
        ItemPrivilege::Account { provider, account } => {
            writeln!(
                out,
                "      {} account: {}",
                rimz::packs::one_line(provider),
                rimz::packs::one_line(account),
            )
        }
        ItemPrivilege::Uncomputed { reason } => {
            writeln!(
                out,
                "      {} — {}",
                render::paint(render::palette::warn(), "cannot compute"),
                rimz::packs::one_line(reason),
            )
        }
    }
}

fn render_team_seat_privilege(
    out: &mut impl Write,
    indent: &str,
    seat: &rimz::trust::TeamSeatPrivilege,
) -> io::Result<()> {
    match (&seat.role, &seat.profile) {
        (Some(role), Some(profile)) => writeln!(
            out,
            "{indent}seat {} ({}):",
            rimz::packs::one_line(role),
            rimz::packs::one_line(profile),
        )?,
        (Some(role), None) => writeln!(out, "{indent}seat {}:", rimz::packs::one_line(role))?,
        (None, Some(profile)) => {
            writeln!(out, "{indent}profile {}:", rimz::packs::one_line(profile))?
        }
        (None, None) => writeln!(out, "{indent}agent:")?,
    }
    let child_indent = format!("{indent}  ");
    render_profile_privilege(out, &child_indent, &seat.privilege)
}

fn render_profile_privilege(
    out: &mut impl Write,
    indent: &str,
    profile: &rimz::trust::ProfilePrivilege,
) -> io::Result<()> {
    let mode_text = match &profile.recorded_mode {
        Some(recorded) => format!(
            "mode {} (recorded {})",
            rimz::packs::one_line(&profile.mode),
            rimz::packs::one_line(recorded),
        ),
        None => format!("mode {}", rimz::packs::one_line(&profile.mode)),
    };
    writeln!(
        out,
        "{indent}{mode_text}, isolation {}, kind {}",
        rimz::packs::one_line(&profile.isolation),
        rimz::packs::one_line(&profile.agent_kind),
    )?;
    if !profile.allowed_tools.is_empty() {
        let tools = profile
            .allowed_tools
            .iter()
            .map(|tool| rimz::packs::one_line(tool))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(out, "{indent}allowed-tools: {tools}")?;
    }
    if !profile.env_keys.is_empty() {
        let keys = profile
            .env_keys
            .iter()
            .map(|key| rimz::packs::one_line(key))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(out, "{indent}env keys: {keys}")?;
    }
    for mref in &profile.machine_profiles {
        let origin_label = match (&mref.origin, &mref.pack) {
            (rimz::trust::MachineProfileOrigin::Home, _) => {
                format!("home profile {}", rimz::packs::one_line(&mref.name))
            }
            (rimz::trust::MachineProfileOrigin::Pack, Some(pack)) => format!(
                "pack profile {}:{}",
                rimz::packs::one_line(pack),
                rimz::packs::one_line(&mref.name),
            ),
            (rimz::trust::MachineProfileOrigin::Pack, None) => {
                format!("pack profile {}", rimz::packs::one_line(&mref.name))
            }
        };
        let relation = match mref.relation {
            rimz::trust::MachineProfileRelation::Parent => "parent",
            rimz::trust::MachineProfileRelation::TeamSeat => "team seat",
            rimz::trust::MachineProfileRelation::Subagent => "subagent",
            rimz::trust::MachineProfileRelation::TaskTarget => "task target",
        };
        writeln!(
            out,
            "{indent}runs as {origin_label} ({relation}, with that profile's powers and env)",
        )?;
    }
    Ok(())
}

fn format_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| rimz::packs::one_line(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_tail_flags(flags: &rimz::trust::TaskTailFlags) -> String {
    let mut parts = Vec::new();
    if let Some(mode) = &flags.mode {
        parts.push(format!("--{}", rimz::packs::one_line(mode)));
    }
    if let Some(isolation) = &flags.isolation {
        parts.push(format!("--isolation {}", rimz::packs::one_line(isolation)));
    }
    if let Some(account) = &flags.account {
        parts.push(format!("--account {}", rimz::packs::one_line(account)));
    }
    if let Some(harness) = &flags.harness {
        parts.push(format!("--harness {}", rimz::packs::one_line(harness)));
    }
    if let Some(model) = &flags.model {
        parts.push(format!("--model {}", rimz::packs::one_line(model)));
    }
    if let Some(tier) = &flags.tier {
        parts.push(format!("--tier {}", rimz::packs::one_line(tier)));
    }
    if flags.subagent_profile {
        parts.push("--subagent-profile".to_owned());
    }
    if let Some(verify) = &flags.verify {
        parts.push(format!("--verify {}", rimz::packs::one_line(verify)));
    }
    if !flags.passthrough.is_empty() {
        parts.push(format!("-- {}", format_argv(&flags.passthrough)));
    }
    parts.join(", ")
}

fn render_item_diff(out: &mut impl Write, diff: &ItemDiff, width: usize) -> io::Result<()> {
    match diff {
        ItemDiff::Config { entries } => render_surface_diff_entries(out, entries, width),
        ItemDiff::Text {
            granted,
            current,
            note,
        } => {
            if let Some(note) = note {
                writeln!(out, "      {}", rimz::packs::one_line(note))?;
            }
            render_text_diff(out, granted, current)
        }
        ItemDiff::Workflow { files } => render_workflow_diff(out, files),
        ItemDiff::Message { detail } => {
            writeln!(out, "      {}", rimz::packs::one_line(detail))
        }
    }
}

fn render_text_diff(out: &mut impl Write, granted: &str, current: &str) -> io::Result<()> {
    let diff = TextDiff::from_lines(granted, current);
    for change in diff.iter_all_changes() {
        let text = rimz::packs::one_line(change.value().trim_end_matches(['\r', '\n']));
        match change.tag() {
            ChangeTag::Delete => {
                writeln!(
                    out,
                    "      {}",
                    render::paint(render::palette::alarm(), &format!("- {text}")),
                )?;
            }
            ChangeTag::Insert => {
                writeln!(
                    out,
                    "      {}",
                    render::paint(render::palette::good(), &format!("+ {text}")),
                )?;
            }
            ChangeTag::Equal => {}
        }
    }
    Ok(())
}

fn render_workflow_diff(out: &mut impl Write, files: &[WorkflowFileDiff]) -> io::Result<()> {
    for file in files {
        let path = rimz::packs::one_line(&file.path);
        let suffix = file
            .note
            .as_deref()
            .map(|note| format!(" ({})", rimz::packs::one_line(note)))
            .unwrap_or_default();
        match file.change {
            SurfaceDiffKind::Added => {
                writeln!(
                    out,
                    "      {}",
                    render::paint(render::palette::good(), &format!("+ {path}{suffix}")),
                )?;
            }
            SurfaceDiffKind::Removed => {
                writeln!(
                    out,
                    "      {}",
                    render::paint(render::palette::alarm(), &format!("- {path}{suffix}")),
                )?;
            }
            SurfaceDiffKind::Changed => {
                writeln!(
                    out,
                    "      {} {}{suffix}",
                    render::paint(render::palette::warn(), "~"),
                    render::paint(render::palette::body().bold(), &path),
                )?;
                if let (Some(granted), Some(current)) =
                    (file.granted.as_deref(), file.current.as_deref())
                {
                    render_text_diff(out, granted, current)?;
                }
            }
        }
    }
    Ok(())
}

fn push_unique_warning(warnings: &mut Vec<String>, warning: String) {
    if !warnings.iter().any(|existing| existing == &warning) {
        warnings.push(warning);
    }
}

fn collect_project_warnings(report: &TrustReport, legacy_notice: bool) -> Vec<String> {
    let mut warnings = Vec::new();
    if legacy_notice {
        push_unique_warning(&mut warnings, trust::LEGACY_TRUST_NOTICE.to_owned());
    }
    for warning in &report.warnings {
        push_unique_warning(&mut warnings, warning.clone());
    }
    for notice in rimz::config::project_key_notices(&report.project_root) {
        push_unique_warning(&mut warnings, notice.to_string());
    }
    let config_unreadable = report
        .unreadable_files
        .iter()
        .any(|file| file.path == report.config_path);
    if !config_unreadable {
        let task_failures = rimz::config::effective::project_task_failures(
            &report.project_root,
            &rimz::disk::paths::rimz_home(),
        );
        if let Some(detail) = task_failures.load_error {
            push_unique_warning(&mut warnings, format!("tasks: {detail}"));
        }
        for (name, reason) in task_failures.refused_rows {
            push_unique_warning(
                &mut warnings,
                format!("task `{}` refused: {reason}", rimz::packs::one_line(&name)),
            );
        }
    }
    for file in &report.unreadable_files {
        if file.path == report.config_path {
            continue;
        }
        let rendered = file.to_string();
        if !warnings.iter().any(|existing| existing.contains(&rendered)) {
            push_unique_warning(&mut warnings, rendered);
        }
    }
    warnings
}

fn trust_banner(report: &TrustReport) -> (String, anstyle::Style) {
    let (summary, role) = render::status::trust_items_summary(
        report.items.iter().map(|item| item.state),
        report.extra_unreadable_count(),
    );
    (summary, render::status::role(role))
}

fn print_agent_report(rows: &[rimz::agents::FolderTrustRow]) -> Result<()> {
    let mut out = render::out();
    writeln!(out, "  agents:")?;
    for row in rows {
        print_folder_trust_row(&mut out, row, |gap| gap.fix(row.kind))?;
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

pub(crate) fn offer_inline_grant(offer: &TrustOffer, question: &str) -> Result<bool> {
    if offer.items.is_empty() {
        return Ok(true);
    }
    let legacy_notice = offer.legacy_notice_due
        && trust::consume_legacy_notice(&offer.project_root)
            .context("clearing legacy trust record")?;
    let mut out = render::err();
    if legacy_notice {
        writeln!(out, "{}", trust::LEGACY_TRUST_NOTICE)?;
    }
    let changed = offer
        .items
        .iter()
        .any(|item| item.state == ItemState::Changed);
    let (banner, style) = if changed {
        (
            "changed — review item changes before granting",
            render::palette::alarm(),
        )
    } else {
        ("pending items require trust", render::palette::warn())
    };
    writeln!(
        out,
        "{} {}",
        render::paint(render::palette::muted(), "trust:"),
        render::paint(style, banner),
    )?;
    if offer.config_path.exists() {
        writeln!(
            out,
            "  config: {}",
            render::home_relative(&offer.config_path.display().to_string())
        )?;
    }
    render_items(
        &mut out,
        "items",
        &offer.items,
        render::terminal_columns(100),
    )?;
    drop(out);

    if !crate::cli::confirm(question)? {
        return Ok(false);
    }

    let outcome = trust::grant_offer(offer).context("granting trust")?;
    let mut err = render::err();
    Ok(render_offer_grant_outcome(&mut err, &outcome)?)
}

pub(crate) fn format_item_list(items: &[ItemId]) -> String {
    items
        .iter()
        .map(ItemId::display_escaped)
        .collect::<Vec<_>>()
        .join(", ")
}

fn render_offer_grant_outcome(
    out: &mut impl Write,
    outcome: &trust::OfferGrant,
) -> io::Result<bool> {
    if outcome.stale.is_empty() {
        writeln!(
            out,
            "{} {}",
            render::paint(render::palette::muted(), "trust:"),
            render::paint(render::status::trust_item(ItemState::Granted), "granted"),
        )?;
        return Ok(true);
    }
    if !outcome.granted.is_empty() {
        writeln!(
            out,
            "{} {} {}",
            render::paint(render::palette::muted(), "trust:"),
            render::paint(render::status::trust_item(ItemState::Granted), "granted"),
            format_item_list(&outcome.granted),
        )?;
    }
    writeln!(
        out,
        "{} {} ({}); run `rimz trust` to review",
        render::paint(render::palette::muted(), "trust:"),
        render::paint(
            render::palette::warn(),
            "changed since the review, left held"
        ),
        format_item_list(&outcome.stale),
    )?;
    Ok(false)
}

fn render_surface_diff_entries(
    out: &mut impl Write,
    entries: &[SurfaceDiffEntry],
    width: usize,
) -> io::Result<()> {
    if entries.is_empty() {
        writeln!(out, "      no field changes")
    } else {
        for entry in entries {
            let path = rimz::packs::one_line(&format_diff_path(&entry.path));
            match entry.kind {
                SurfaceDiffKind::Added => {
                    writeln!(
                        out,
                        "      {}",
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
                        "      {}",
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
                        "      {} {}",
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
    const FIRST_PREFIX: &str = "        - ";
    const CONTINUATION_PREFIX: &str = "          ";
    let content_width = width.saturating_sub(FIRST_PREFIX.width()).max(1);
    for (index, line) in wrap_block(spans, content_width).into_iter().enumerate() {
        if index == 0 {
            write!(
                out,
                "        {}",
                render::paint(style, &format!("{sigil} "))
            )?;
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
        "(value)".to_owned()
    } else {
        rendered
    }
}

fn format_diff_value(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::String(value)) => value.clone(),
        // Valid serde_json::Value instances always serialize to JSON.
        Some(value) => serde_json::to_string(value).expect("diff value serializes"),
        None => "null".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_stripped(entries: &[SurfaceDiffEntry], width: usize) -> String {
        let mut out = anstream::StripStream::new(Vec::new());
        render_surface_diff_entries(&mut out, entries, width).expect("render surface diff");
        String::from_utf8(out.into_inner()).expect("utf-8")
    }

    fn changed_string(old: &str, new: &str) -> SurfaceDiffEntry {
        SurfaceDiffEntry {
            kind: SurfaceDiffKind::Changed,
            path: vec!["prompt".to_owned()],
            granted: Some(serde_json::json!(old)),
            current: Some(serde_json::json!(new)),
        }
    }

    #[test]
    fn changed_string_renders_path_and_raw_value_blocks() {
        let entry = changed_string("Repair the old prompt.", "Repair the new prompt.");
        let rendered = render_stripped(&[entry], 100);

        assert!(rendered.contains("      ~ prompt\n"));
        assert!(rendered.contains("        - Repair the old prompt.\n"));
        assert!(rendered.contains("        + Repair the new prompt.\n"));
    }

    #[test]
    fn value_blocks_wrap_to_width_with_a_hanging_indent() {
        let entry = changed_string(
            "Repair the scheduled repository sync and rerun every required check.",
            "Repair the scheduled repository sync, preserve intent, and rerun every required check.",
        );
        let rendered = render_stripped(&[entry], 34);

        assert!(
            rendered.lines().all(|line| line.width() <= 34),
            "rendered lines stay within the requested width:\n{rendered}"
        );
        assert!(
            rendered.lines().any(|line| line.starts_with("          ")),
            "wrapped lines carry the hanging indent:\n{rendered}"
        );

        let mut out = anstream::StripStream::new(Vec::new());
        write_block(
            &mut out,
            '-',
            render::palette::alarm(),
            &[Span::plain("first line\nsecond line".to_owned())],
            34,
        )
        .expect("render multiline block");
        let multiline = String::from_utf8(out.into_inner()).expect("utf-8");
        assert_eq!(multiline, "        - first line\n          second line\n");
    }

    #[test]
    fn word_changes_are_bold_without_emphasizing_the_shared_prefix() {
        let entry = changed_string("shared old tail", "shared new tail");
        let mut out = Vec::new();
        render_surface_diff_entries(&mut out, &[entry], 100).expect("render styled diff");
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
                path: vec!["prompt".to_owned()],
                granted: None,
                current: Some(serde_json::json!("new task")),
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Removed,
                path: vec!["OLD".to_owned()],
                granted: Some(serde_json::json!({"enabled": false})),
                current: None,
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Changed,
                path: vec!["args".to_owned()],
                granted: Some(serde_json::json!(["old", 1])),
                current: Some(serde_json::json!(["new", 2])),
            },
        ];
        let rendered = render_stripped(&entries, 100);

        assert!(rendered.contains("      + prompt\n        + new task\n"));
        assert!(rendered.contains("      - OLD\n        - {\"enabled\":false}\n"));
        assert!(rendered.contains("      ~ args\n        - [\"old\",1]\n"));
        assert!(rendered.contains("        + [\"new\",2]\n"));
    }

    #[test]
    fn value_blocks_escape_repository_controls_and_keep_line_breaks() {
        let entries = [
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Changed,
                path: vec!["command".to_owned(), "[0]".to_owned()],
                granted: Some(serde_json::json!("rust")),
                current: Some(serde_json::json!("\u{1b}]0;pwned\u{7}x")),
            },
            SurfaceDiffEntry {
                kind: SurfaceDiffKind::Added,
                path: vec!["K\u{1b}[2J".to_owned()],
                granted: None,
                current: Some(serde_json::json!("first\u{9b}line\nsecond line")),
            },
        ];
        assert_eq!(
            render_stripped(&entries, 100),
            concat!(
                "      ~ command[0]\n",
                "        - rust\n",
                r"        + \u{1b}]0;pwned\u{7}x",
                "\n",
                r"      + K\u{1b}[2J",
                "\n",
                r"        + first\u{9b}line",
                "\n",
                "          second line\n",
            )
        );
    }

    #[test]
    fn empty_surface_diff_reports_no_field_changes() {
        assert_eq!(render_stripped(&[], 100), "      no field changes\n");
    }

    #[test]
    fn item_rendering_escapes_hostile_names_and_text_diff_lines() {
        let item = ItemReport {
            id: ItemId::new(ItemKind::Agent, "bad\x1b[31m\nname"),
            state: ItemState::Changed,
            current_digest: Some("sha256:new".to_owned()),
            granted_digest: Some("sha256:old".to_owned()),
            granted_at: None,
            diff: Some(ItemDiff::Text {
                granted: "old\x1b[2Jline\n".to_owned(),
                current: "new\x07line\n".to_owned(),
                note: Some(
                    "symlink target changed: a\x1b[31m\nb -> c; file mode changed: file -> file+x"
                        .to_owned(),
                ),
            }),
            reason: None,
            privilege: None,
            source_path: None,
        };
        let mut out = anstream::StripStream::new(Vec::new());
        render_items(&mut out, "items", &[item], 100).expect("render items");
        let rendered = String::from_utf8(out.into_inner()).expect("utf-8");
        assert!(!rendered.contains('\x1b'), "{rendered:?}");
        assert!(!rendered.contains('\x07'), "{rendered:?}");
        assert!(
            rendered.contains(r"agent:bad\u{1b}[31m\nname"),
            "{rendered}"
        );
        let note_pos = rendered
            .find(r"      symlink target changed: a\u{1b}[31m\nb -> c; file mode changed: file -> file+x")
            .expect("escaped text diff note rendered");
        let del_pos = rendered
            .find(r"- old\u{1b}[2Jline")
            .expect("escaped deleted line");
        assert!(
            note_pos < del_pos,
            "note must precede text diff:\n{rendered}"
        );
        assert!(rendered.contains(r"+ new\u{7}line"), "{rendered}");
    }

    #[test]
    fn item_rendering_displays_privilege_details_and_escapes_hostile_strings() {
        use rimz::trust::{
            MachineProfileOrigin, MachineProfileRef, MachineProfileRelation, ProfilePrivilege,
            TaskPrivilege, TaskTailFlags, TeamSeatPrivilege,
        };

        let items = vec![
            ItemReport {
                id: ItemId::new(ItemKind::Agent, "coder"),
                state: ItemState::New,
                current_digest: Some("sha256:a".to_owned()),
                granted_digest: None,
                granted_at: None,
                diff: None,
                reason: None,
                privilege: Some(ItemPrivilege::Profile(ProfilePrivilege {
                    agent_kind: "codex".to_owned(),
                    mode: "yolo".to_owned(),
                    recorded_mode: Some("auto-approve".to_owned()),
                    isolation: "host".to_owned(),
                    allowed_tools: vec!["Bash(\x1b[31mrm)".to_owned()],
                    env_keys: vec!["HOME_TOKEN".to_owned()],
                    machine_profiles: vec![MachineProfileRef {
                        name: "home\x07base".to_owned(),
                        origin: MachineProfileOrigin::Home,
                        pack: None,
                        relation: MachineProfileRelation::Parent,
                        runs_with_profile_powers_and_env: true,
                    }],
                })),
                source_path: None,
            },
            ItemReport {
                id: ItemId::new(ItemKind::Task, "audit"),
                state: ItemState::New,
                current_digest: Some("sha256:b".to_owned()),
                granted_digest: None,
                granted_at: None,
                diff: None,
                reason: None,
                privilege: Some(ItemPrivilege::Task(TaskPrivilege {
                    launch_kind: "agent".to_owned(),
                    target: Some("crew:auditor".to_owned()),
                    command: Vec::new(),
                    commands: Vec::new(),
                    tail_flags: TaskTailFlags {
                        mode: Some("yolo".to_owned()),
                        ..Default::default()
                    },
                    seats: vec![TeamSeatPrivilege {
                        role: None,
                        profile: Some("crew:auditor".to_owned()),
                        privilege: ProfilePrivilege {
                            agent_kind: "claude".to_owned(),
                            mode: "yolo".to_owned(),
                            recorded_mode: None,
                            isolation: "sandbox".to_owned(),
                            allowed_tools: Vec::new(),
                            env_keys: vec!["PACK_KEY".to_owned()],
                            machine_profiles: vec![MachineProfileRef {
                                name: "auditor".to_owned(),
                                origin: MachineProfileOrigin::Pack,
                                pack: Some("crew".to_owned()),
                                relation: MachineProfileRelation::TaskTarget,
                                runs_with_profile_powers_and_env: true,
                            }],
                        },
                    }],
                    workflow_origin: None,
                })),
                source_path: None,
            },
            ItemReport {
                id: ItemId::new(ItemKind::Agent, "broken"),
                state: ItemState::New,
                current_digest: Some("sha256:c".to_owned()),
                granted_digest: None,
                granted_at: None,
                diff: None,
                reason: None,
                privilege: Some(ItemPrivilege::Uncomputed {
                    reason: "bad\x1b[2Jparent\nline".to_owned(),
                }),
                source_path: None,
            },
        ];

        let mut out = anstream::StripStream::new(Vec::new());
        render_items(&mut out, "items", &items, 100).expect("render items");
        let rendered = String::from_utf8(out.into_inner()).expect("utf-8");

        assert!(!rendered.contains('\x1b'), "{rendered:?}");
        assert!(!rendered.contains('\x07'), "{rendered:?}");
        assert!(rendered.contains("mode yolo"), "{rendered}");
        assert!(rendered.contains("auto-approve"), "{rendered}");
        assert!(rendered.contains("isolation host"), "{rendered}");
        assert!(rendered.contains(r"Bash(\u{1b}[31mrm)"), "{rendered}");
        assert!(rendered.contains("HOME_TOKEN"), "{rendered}");
        assert!(
            rendered.contains(r"home profile home\u{7}base")
                && rendered.contains("with that profile's powers and env"),
            "{rendered}"
        );
        assert!(
            rendered.contains("pack profile crew:auditor")
                && rendered.contains("with that profile's powers and env"),
            "{rendered}"
        );
        assert!(rendered.contains("--yolo"), "{rendered}");
        assert!(
            rendered.contains(r"cannot compute") && rendered.contains(r"bad\u{1b}[2Jparent\nline"),
            "{rendered}"
        );
    }

    #[test]
    fn inline_offer_grant_reports_items_changed_since_review() {
        let dir = tempfile::tempdir().expect("dir");
        let home = tempfile::tempdir().expect("home");
        let report = trust::status_with_roots(dir.path(), home.path()).expect("empty status");
        let partial = trust::OfferGrant {
            report: report.clone(),
            granted: vec![ItemId::new(ItemKind::Task, "gamma")],
            stale: vec![ItemId::new(ItemKind::Task, "al\x1b[31mpha")],
        };
        let mut out = anstream::StripStream::new(Vec::new());
        let all_granted = render_offer_grant_outcome(&mut out, &partial).expect("render partial");
        assert!(!all_granted);
        let rendered = String::from_utf8(out.into_inner()).expect("utf-8");
        assert!(!rendered.contains('\x1b'), "{rendered:?}");
        assert!(rendered.contains("trust: granted task:gamma"), "{rendered}");
        assert!(
            rendered.contains(r"changed since the review, left held (task:al\u{1b}[31mpha)"),
            "{rendered}"
        );

        let complete = trust::OfferGrant {
            report,
            granted: vec![ItemId::new(ItemKind::Task, "gamma")],
            stale: Vec::new(),
        };
        let mut out = anstream::StripStream::new(Vec::new());
        assert!(render_offer_grant_outcome(&mut out, &complete).expect("render complete"));
        let rendered = String::from_utf8(out.into_inner()).expect("utf-8");
        assert_eq!(rendered, "trust: granted\n");
    }

    #[test]
    fn workflow_task_rendering_shows_account_and_tail_flags() {
        use rimz::trust::{TaskPrivilege, TaskTailFlags};

        let item = ItemReport {
            id: ItemId::new(ItemKind::Task, "deploy"),
            state: ItemState::New,
            current_digest: Some("sha256:w".to_owned()),
            granted_digest: None,
            granted_at: None,
            diff: None,
            reason: None,
            privilege: Some(ItemPrivilege::Task(TaskPrivilege {
                launch_kind: "workflow".to_owned(),
                target: Some("ship".to_owned()),
                command: Vec::new(),
                commands: Vec::new(),
                tail_flags: TaskTailFlags {
                    isolation: Some("host".to_owned()),
                    account: Some("prod".to_owned()),
                    ..Default::default()
                },
                seats: Vec::new(),
                workflow_origin: Some("repo".to_owned()),
            })),
            source_path: None,
        };

        let mut out = anstream::StripStream::new(Vec::new());
        render_items(&mut out, "items", &[item], 100).expect("render items");
        let rendered = String::from_utf8(out.into_inner()).expect("utf-8");
        assert!(
            rendered.contains("workflow ship (repo; --isolation host, --account prod)"),
            "{rendered}"
        );
    }

    #[test]
    fn task_tail_flag_tables_match_clap_launch_commands() {
        use clap::CommandFactory;
        use rimz::config::LaunchKind;
        use rimz::testkit::task_tail_value_flags;
        use std::collections::BTreeMap;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Arity {
            None,
            Optional,
            Required,
        }

        let cases: &[(&[&str], LaunchKind, bool)] = &[
            (&["agents"], LaunchKind::Agent, false),
            (&["agents", "resume"], LaunchKind::Agent, true),
            (&["teams", "launch"], LaunchKind::Team, false),
            (&["workflow", "run"], LaunchKind::Workflow, false),
        ];

        for &(path, kind, resume_subcommand) in cases {
            let mut root = crate::cli::Cli::command();
            root.build();
            let mut cmd = &root;
            for step in path {
                cmd = cmd
                    .find_subcommand(step)
                    .unwrap_or_else(|| panic!("missing subcommand `{step}` in `{path:?}`"));
            }

            let mut clap_flags: BTreeMap<String, Arity> = BTreeMap::new();
            for arg in cmd.get_arguments() {
                if arg.is_positional() {
                    continue;
                }
                let id = arg.get_id().as_str();
                if matches!(id, "help" | "version") {
                    continue;
                }
                let range = arg.get_num_args().unwrap_or_else(|| {
                    if arg.get_action().takes_values() {
                        1.into()
                    } else {
                        0.into()
                    }
                });
                let arity = if !arg.get_action().takes_values()
                    || arg.is_require_equals_set()
                    || range.max_values() == 0
                {
                    Arity::None
                } else if range.min_values() == 0 && range.max_values() == 1 {
                    Arity::Optional
                } else if range.min_values() == 1 && range.max_values() == 1 {
                    Arity::Required
                } else {
                    panic!(
                        "unsupported flag arity {range:?} on `{id}` in `{}`",
                        path.join(" ")
                    );
                };
                for short in arg.get_short_and_visible_aliases().unwrap_or_default() {
                    clap_flags.insert(format!("-{short}"), arity);
                }
                for long in arg.get_long_and_visible_aliases().unwrap_or_default() {
                    clap_flags.insert(format!("--{long}"), arity);
                }
            }

            let (required, optional) = task_tail_value_flags(kind, resume_subcommand);
            for (flag, clap_arity) in &clap_flags {
                let table_arity = if required.contains(&flag.as_str()) {
                    Arity::Required
                } else if optional.contains(&flag.as_str()) {
                    Arity::Optional
                } else {
                    Arity::None
                };
                assert_eq!(
                    table_arity,
                    *clap_arity,
                    "flag `{flag}` on `rimz {}` disagrees with task_tail_value_flags",
                    path.join(" ")
                );
            }
            for flag in required {
                assert_eq!(
                    clap_flags.get(*flag),
                    Some(&Arity::Required),
                    "stale or misclassified required flag `{flag}` for `rimz {}`",
                    path.join(" ")
                );
            }
            for flag in optional {
                assert_eq!(
                    clap_flags.get(*flag),
                    Some(&Arity::Optional),
                    "stale or misclassified optional flag `{flag}` for `rimz {}`",
                    path.join(" ")
                );
            }
        }
    }
}
