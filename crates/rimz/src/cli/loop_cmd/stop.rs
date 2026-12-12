//! Stop an active loop runner through durable cancellation and a SIGTERM backstop, then
//! forward a stop to everything alive the task's fires launched.

use super::*;
use rimz::harness::schedule::launches::Launch;
use rimz::harness::schedule::run_control::StopOutcome;

pub(super) fn stop(name: &str, globals: &GlobalFlags) -> Result<()> {
    let catalog = task_catalog(globals)?;
    let rows: Vec<&LoadedTask> = catalog.named_rows(name).collect();
    let targets: Vec<(PathBuf, Option<&LoadedTask>)> = if !rows.is_empty() {
        rows.into_iter()
            .map(|task| (task.entry().resolved_root(), Some(task)))
            .collect()
    } else {
        let root = match in_flight_without_row(name, globals)? {
            Some((root, _)) => root,
            // A removed task's live launch is still the task's to stop.
            None => project_root_for_globals(globals)
                .filter(|root| {
                    task_id(name, None, Some(root))
                        .and_then(|id| alive_launches(&id, root).ok())
                        .is_some_and(|(alive, _)| !alive.is_empty())
                })
                .ok_or_else(|| {
                    anyhow::anyhow!("no loop task named `{name}`; see `rimz loop list`")
                })?,
        };
        vec![(root, None)]
    };

    let mut seen_roots = std::collections::BTreeSet::new();
    let mut outcomes = Vec::new();
    let mut pane_open = Vec::new();
    for (root, _) in &targets {
        if !seen_roots.insert(root.clone()) {
            continue;
        }
        let (outcome, open) = stop_active_run(name, root, globals)?;
        if !matches!(outcome, StopOutcome::NoActiveRun) {
            outcomes.push(outcome);
        }
        pane_open.extend(open);
    }

    let mut seen_ids = std::collections::BTreeSet::new();
    let mut stopped = 0;
    let mut failures = Vec::new();
    for (root, task) in &targets {
        let Some(id) = task_id(name, *task, Some(root)) else {
            continue;
        };
        if !seen_ids.insert((root.clone(), id.clone())) {
            continue;
        }
        let (count, errs) = stop_alive_launches_for_id(name, &id, root, globals)?;
        stopped += count;
        failures.extend(errs);
    }

    if outcomes.is_empty() {
        if stopped == 0 && failures.is_empty() {
            writeln!(ui::out(), "loop `{name}`: no active run")?;
        }
    } else {
        for outcome in outcomes {
            if let StopOutcome::Stopped {
                run_id,
                signaled,
                waiting,
            } = outcome
            {
                let run_id = run_id.map(|id| format!(" · run {id}")).unwrap_or_default();
                let backstop = if signaled { " · SIGTERM" } else { "" };
                writeln!(ui::out(), "loop `{name}`: stopped{run_id}{backstop}")?;
                if waiting > 0 {
                    let noun = if waiting == 1 { "trigger" } else { "triggers" };
                    writeln!(
                        ui::out(),
                        "  {waiting} {noun} waiting · next starts now; `rimz loop pause {name}` drops them"
                    )?;
                }
            }
        }
    }
    failures.extend(pane_open);
    if !failures.is_empty() {
        bail!(failures.join("\n"));
    }
    Ok(())
}

/// Forward a stop to each launch alive under one of the task's fires, through its own public
/// stop: `rimz workflow cancel` for a workflow run, the supervised stop for a `-p` run, and
/// `rimz agents stop` for an agent (a team is its agents), and SIGTERM for a fire's launch
/// child, which a `-p` child answers with a durable cancel. A launch that fails to stop leaves
/// the others to try, and its error is returned beside the count stopped.
fn stop_alive_launches_for_id(
    name: &str,
    id: &rimz::ids::TaskId,
    root: &Path,
    globals: &GlobalFlags,
) -> Result<(usize, Vec<String>)> {
    let (alive, rows) = alive_launches(id, root)?;
    let mut stopped = 0;
    let mut failures = Vec::new();
    for launch in &alive {
        let address = launch.launch.address(&rows);
        let result = match &launch.launch {
            Launch::Workflow(run) => StatePaths::for_project_root(root)
                .map_err(anyhow::Error::from)
                .and_then(|state| rimz::launcher::workflow_start::cancel(&state, &run.id))
                .map(|()| None),
            Launch::Supervised(run) => stop_supervised(name, root, run, globals),
            Launch::Agent(_) => {
                forward_stop(root, globals, ["agents", "stop", address.as_str()]).map(|()| None)
            }
            Launch::Child { child, .. } => {
                if rimz::child_process::signal_process_term(child.pid, child.start.as_deref()) {
                    Ok(None)
                } else {
                    Err(anyhow::anyhow!("the process did not take SIGTERM"))
                }
            }
        };
        match result {
            Ok(pane_open) => {
                stopped += 1;
                let label = match &launch.launch {
                    Launch::Agent(agent) => {
                        rimz::address::handle_with_name(&address, agent.name.as_deref())
                    }
                    Launch::Workflow(_) | Launch::Supervised(_) => format!("run {address}"),
                    Launch::Child { .. } => format!("launch process {address}"),
                };
                writeln!(ui::out(), "loop `{name}`: stopped · {label}")?;
                failures.extend(pane_open);
            }
            Err(err) => failures.push(match &launch.launch {
                Launch::Workflow(_) => {
                    format!("loop `{name}`: workflow run {address} not canceled: {err:#}")
                }
                Launch::Supervised(_) => format!("loop `{name}`: run {address}: {err:#}"),
                Launch::Agent(agent) => format!(
                    "loop `{name}`: {} not stopped: {err:#}",
                    rimz::address::handle_with_name(&address, agent.name.as_deref())
                ),
                Launch::Child { .. } => {
                    format!("loop `{name}`: launch process {address} not stopped: {err:#}")
                }
            }),
        }
    }
    Ok((stopped, failures))
}

fn stop_supervised(
    name: &str,
    root: &Path,
    run: &rimz::store::run::RunRecord,
    globals: &GlobalFlags,
) -> Result<Option<String>> {
    let workspace = rimz::WorkspaceResolver::resolve(root, None)
        .with_context(|| format!("resolving project root at {}", root.display()))?;
    let paths = StatePaths::for_project_root(&workspace.project_root)?;
    stop_owned_run(name, Some(&workspace), paths, run, globals)
}

/// Run one child `rimz` stop command in the task's room, rooted there and under this command's
/// `--mux`, failing with its stderr.
fn forward_stop<I, S>(root: &Path, globals: &GlobalFlags, args: I) -> Result<()>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let mut command = std::process::Command::new(rimz::proc::rimz_exe());
    command.arg("--root").arg(root);
    if let Some(mux) = globals.mux {
        command.args(["--mux", mux.as_str()]);
    }
    let output = command
        .args(args)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .output()?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}
