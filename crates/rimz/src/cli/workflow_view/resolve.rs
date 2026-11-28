//! Workflow run targets: what `rimz workflow` commands select, and the copyable command that
//! names a run through that same selection.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use rimz::disk::paths;
use rimz::ids::WorkflowRunId;
use rimz::store::workflow::{self as records, RunAddress, RunOrigin, RunRecord, ScopeKind};

use crate::cli::GlobalFlags;
use crate::cli::render;
use crate::cli::usage::{UsageError, shell_command};

enum Target {
    Id(
        #[cfg_attr(
            not(test),
            expect(dead_code, reason = "only the tests read which runs it names")
        )]
        WorkflowRunId,
    ),
    Address(RunAddress),
    Workflow(String),
}

pub(in crate::cli) struct Located {
    pub(in crate::cli) record: RunRecord,
}

enum Picked {
    Run(usize),
    Workflow(
        #[cfg_attr(
            not(test),
            expect(dead_code, reason = "only the tests read which runs it names")
        )]
        Vec<usize>,
    ),
}

pub(in crate::cli) fn caller(globals: &GlobalFlags) -> Option<rimz::ResolvedWorkspace> {
    let workspace =
        rimz::workspace::WorkspaceResolver::resolve_participant(".", globals.root.clone()).ok()?;
    let recorded = paths::StatePaths::for_project_root(&workspace.project_root)
        .ok()
        .is_some_and(|state| rimz::workspace::record::read(&state.workspace_record).is_ok());
    if globals.root.is_none()
        && workspace.root_class == rimz::workspace::RootClass::Directory
        && !recorded
    {
        return None;
    }
    Some(workspace)
}

/// Every live run this RimZ runs, across all rooms. A room whose live directory cannot be read
/// is skipped.
pub(in crate::cli) fn all() -> Result<Vec<Located>> {
    let mut runs = Vec::new();
    for state in paths::recorded_rooms_under(&paths::rimz_home())? {
        let records = match records::live_runs(&state) {
            Ok(records) => records,
            Err(error) => {
                tracing::debug!(path = %state.root.display(), %error,
                    "skipping room with unreadable workflow homes");
                continue;
            }
        };
        for record in records {
            runs.push(Located { record });
        }
    }
    Ok(runs)
}

/// What `workflow show` selects by address among: every live run, and every finished run this
/// RimZ reads. A room whose finished directory cannot be read adds none.
fn shown() -> Result<Vec<Located>> {
    let mut runs = all()?;
    for state in paths::recorded_rooms_under(&paths::rimz_home())? {
        let Ok(homes) = state.finished_workflow_runs() else {
            continue;
        };
        for paths in homes {
            if let Ok(records::RunClass::Current(record)) = records::classify(&paths) {
                runs.push(Located { record: *record });
            }
        }
    }
    Ok(runs)
}

pub(in crate::cli) fn command(
    verb: &str,
    targets: &[&str],
    root: Option<&Path>,
    at: Option<&str>,
    flags: &[&str],
) -> String {
    let at_args = match at {
        Some(node) if node.starts_with('-') => vec![format!("--at={node}")],
        Some(node) => vec!["--at".into(), node.into()],
        None => Vec::new(),
    };
    let flags = flags
        .iter()
        .copied()
        .chain(at_args.iter().map(String::as_str));
    let args = ["workflow", verb].into_iter();
    let command = if targets.iter().any(|target| target.starts_with('-')) {
        shell_command(
            args.chain(flags)
                .chain(["--"])
                .chain(targets.iter().copied()),
        )
    } else {
        shell_command(args.chain(targets.iter().copied()).chain(flags))
    };
    format!("{} {command}", rimz_prefix(root))
}

/// `rimz`, with `--root` when the command must reach another room.
pub(in crate::cli) fn rimz_prefix(root: Option<&Path>) -> String {
    root.map_or_else(
        || "rimz".into(),
        |root| {
            let root = render::home_relative_path(root);
            if let Some(tail) = root.strip_prefix("~/") {
                // Keep tilde expansion outside the quoted path tail.
                format!("rimz --root ~/{}", shell_command([tail]))
            } else if root == "~" {
                "rimz --root ~".into()
            } else {
                shell_command(["rimz", "--root", &root])
            }
        },
    )
}

pub(in crate::cli) fn run_command(
    record: &RunRecord,
    verb: &str,
    globals: &GlobalFlags,
    at: Option<&str>,
    step: Option<&str>,
    flags: &[&str],
) -> String {
    RunCommands::new(record, globals).command(verb, at, step, flags)
}

/// Names many runs for copyable commands against one load of every room's runs, and one caller
/// resolution per room the runs live in.
pub(in crate::cli) struct RunTargets {
    globals: GlobalFlags,
    runs: Option<Vec<Located>>,
    home: Option<rimz::ResolvedWorkspace>,
    rooms: RefCell<BTreeMap<PathBuf, Option<rimz::ResolvedWorkspace>>>,
}

impl RunTargets {
    pub(in crate::cli) fn load(globals: &GlobalFlags) -> Self {
        let mut globals = globals.clone();
        globals.root = None;
        Self {
            home: caller(&globals),
            runs: shown().ok(),
            globals,
            rooms: RefCell::default(),
        }
    }

    pub(in crate::cli) fn commands<'a>(&self, record: &'a RunRecord) -> RunCommands<'a> {
        let home = self.home.as_ref().map(|workspace| &workspace.project_root);
        let elsewhere = home != Some(&record.project_root);
        let mut context = self.globals.clone();
        context.root = elsewhere.then(|| record.project_root.clone());
        let address = record.address().to_string();
        // A try answers to its id alone: a real run started beside it later takes the address.
        let runs = self.runs.as_deref().filter(|_| !record.once);
        let selected = runs.and_then(|runs| {
            let workspace = match &context.root {
                None => self.home.clone(),
                Some(root) => self
                    .rooms
                    .borrow_mut()
                    .entry(root.clone())
                    .or_insert_with(|| caller(&context))
                    .clone(),
            };
            let target = Target::parse(&address).ok()?;
            let home = || home.cloned();
            match pick(
                &target,
                &address,
                "show",
                workspace.as_ref(),
                home,
                runs,
                None,
                None,
                &[],
            ) {
                Ok(Picked::Run(index)) => Some(&runs[index].record.id),
                _ => None,
            }
        });
        let target = if selected == Some(&record.id) {
            address
        } else {
            record.id.to_string()
        };
        RunCommands {
            record,
            target,
            root: context.root,
        }
    }
}

pub(in crate::cli) struct RunCommands<'a> {
    record: &'a RunRecord,
    target: String,
    root: Option<PathBuf>,
}

impl<'a> RunCommands<'a> {
    pub(in crate::cli) fn new(record: &'a RunRecord, globals: &GlobalFlags) -> Self {
        RunTargets::load(globals).commands(record)
    }

    /// What `workflow show` selects this run by: its address, or its id when the address
    /// would select another run.
    pub(in crate::cli) fn target(&self) -> &str {
        &self.target
    }

    pub(in crate::cli) fn command(
        &self,
        verb: &str,
        at: Option<&str>,
        step: Option<&str>,
        flags: &[&str],
    ) -> String {
        let target = if verb != "show" && self.record.state.is_terminal() {
            self.record.id.as_str()
        } else {
            &self.target
        };
        let targets = std::iter::once(target).chain(step).collect::<Vec<_>>();
        command(verb, &targets, self.root.as_deref(), at, flags)
    }
}

impl Target {
    fn parse(raw: &str) -> Result<Self> {
        if let Ok(id) = raw.parse::<WorkflowRunId>() {
            return Ok(Self::Id(id));
        }
        if !raw.contains('#') {
            return Ok(Self::Workflow(raw.into()));
        }
        let address = raw.parse().map_err(|_| {
            UsageError::new(format!(
                "run address `{raw}` must be <workflow>#<checkout>; workflow and checkout must be nonempty, and the checkout holds no `#`"
            ))
        })?;
        Ok(Self::Address(address))
    }
}

fn candidate_target(record: &RunRecord, runs: &[&Located]) -> String {
    let address = record.address();
    let shared = runs.iter().any(|other| {
        other.record.id != record.id
            && other.record.project_root == record.project_root
            && other.record.address() == address
    });
    if record.once || shared {
        record.id.to_string()
    } else {
        address.to_string()
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "select's inputs, with the home scan and caller lookup passed in for batch naming"
)]
fn pick(
    target: &Target,
    raw: &str,
    verb: &str,
    workspace: Option<&rimz::ResolvedWorkspace>,
    home: impl FnOnce() -> Option<PathBuf>,
    all: &[Located],
    at: Option<&str>,
    step: Option<&str>,
    flags: &[&str],
) -> Result<Picked> {
    let root = workspace.map(|workspace| workspace.project_root.as_path());
    let name = match target {
        Target::Address(address) => &address.workflow,
        Target::Workflow(name) => name,
        Target::Id(_) => unreachable!("select returns ids before picking"),
    };
    // `workflow show` answers a task's name before selecting, so a bare name it selects names
    // the deployed workflow, never a task's inline runs.
    let deployed_only = verb == "show" && matches!(target, Target::Workflow(_));
    let mut runs = all
        .iter()
        .filter(|run| run.record.workflow == *name)
        .filter(|run| !deployed_only || run.record.origin == RunOrigin::Deployed)
        .collect::<Vec<_>>();
    let mut components = Path::new(name).components();
    let definition = matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
        && super::definition_dir(Path::new(name)).is_ok_and(|dir| dir.is_some());
    let known = !runs.is_empty() || definition;
    let local_workflow = runs
        .iter()
        .any(|run| Some(run.record.project_root.as_path()) == root);
    let live_addresses = runs
        .iter()
        .filter(|run| !run.record.state.is_terminal())
        .filter(|run| !local_workflow || Some(run.record.project_root.as_path()) == root)
        .map(|run| run.record.address().to_string())
        .collect::<BTreeSet<_>>();
    runs.retain(|run| match target {
        Target::Address(address) => address.selects(&run.record),
        _ => true,
    });
    if verb != "show" || matches!(target, Target::Workflow(_)) {
        runs.retain(|run| !run.record.state.is_terminal());
    }
    if runs
        .iter()
        .any(|run| Some(run.record.project_root.as_path()) == root)
    {
        runs.retain(|run| Some(run.record.project_root.as_path()) == root);
    }
    let roots = runs
        .iter()
        .map(|run| &run.record.project_root)
        .collect::<BTreeSet<_>>();
    if roots.len() > 1 && !matches!(target, Target::Address(_)) {
        let commands = runs
            .iter()
            .map(|run| {
                let target = candidate_target(&run.record, &runs);
                let targets = std::iter::once(target.as_str())
                    .chain(step)
                    .collect::<Vec<_>>();
                command(verb, &targets, Some(&run.record.project_root), at, flags)
            })
            .collect::<BTreeSet<_>>();
        bail!(
            "ambiguous workflow run {raw}:\n{}",
            commands.into_iter().collect::<Vec<_>>().join("\n")
        );
    }
    let index_of = |run: &Located| {
        all.iter()
            .position(|other| std::ptr::eq(other, run))
            .expect("every picked run is borrowed from all")
    };
    if matches!(target, Target::Workflow(_)) && verb == "show" {
        if !known {
            bail!("unknown workflow {name}");
        }
        return Ok(Picked::Workflow(runs.into_iter().map(index_of).collect()));
    }
    if let Target::Address(address) = target
        && let Some(record) = address.newest(runs.iter().map(|run| &run.record), root)
    {
        return Ok(Picked::Run(
            all.iter()
                .position(|other| std::ptr::eq(&other.record, record))
                .expect("every picked run is borrowed from all"),
        ));
    }
    if matches!(target, Target::Workflow(_))
        && let Some(workspace) = workspace
    {
        let local = |run: &&Located| {
            run.record.scope.path == workspace.worktree_root
                || (run.record.scope.kind == ScopeKind::Project
                    && run.record.project_root == workspace.project_root)
        };
        if runs.iter().any(local) {
            runs.retain(local);
        }
    }
    // A bare address names the real run beside a try; the try is reached by its id.
    if runs.iter().any(|run| !run.record.once) {
        runs.retain(|run| !run.record.once);
    }
    if runs.len() > 1 {
        let caller_root = home();
        let choices = runs
            .iter()
            .map(|run| {
                let target = candidate_target(&run.record, &runs);
                let root = (caller_root.as_ref() != Some(&run.record.project_root))
                    .then_some(run.record.project_root.as_path());
                format!(
                    "  {} {}\n    {}",
                    run.record.id,
                    run.record.scope.path.display(),
                    command(
                        verb,
                        &std::iter::once(target.as_str())
                            .chain(step)
                            .collect::<Vec<_>>(),
                        root,
                        at,
                        flags
                    )
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        bail!("ambiguous workflow run {raw}:\n{choices}");
    }
    if let Some(run) = runs.pop() {
        return Ok(Picked::Run(index_of(run)));
    }
    let miss = match target {
        Target::Address(address) => format!("no {} run in {}", address.workflow, address.lane),
        _ => format!("{name} has no live runs"),
    };
    let hint = if live_addresses.is_empty() {
        format!("{name} has no live runs")
    } else {
        format!(
            "live runs: {}",
            live_addresses.into_iter().collect::<Vec<_>>().join(", ")
        )
    };
    if miss == hint {
        bail!("{miss}");
    }
    bail!("{miss}\n{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(root: &str) -> rimz::ResolvedWorkspace {
        let root = PathBuf::from(root);
        rimz::ResolvedWorkspace {
            workspace_id: rimz::ids::WorkspaceId::from_project_root(&root),
            project_root: root.clone(),
            cwd_project_root: None,
            root_class: rimz::workspace::RootClass::Repo,
            worktree_root: root.clone(),
            worktree_branch: None,
            session_name: format!("rimz-{}", root.display()),
            mux_hint: None,
        }
    }

    fn run(root: &str, lane: &str, state: &str, second: i64) -> Located {
        let at = jiff::Timestamp::from_second(second).unwrap();
        let record: RunRecord = serde_json::from_value(serde_json::json!({
            "version": rimz::store::workflow::VERSION, "id": WorkflowRunId::new(), "workflow": "review", "task": "sweep",
            "spec_dir": "/spec",
            "scope": { "kind": "worktree", "path": format!("{root}/{lane}") },
            "project_root": root, "created_at": at, "state": state, "node": "gate",
            "entered_at": at, "terminal_at": (state != "active").then_some(at),
            "visits": {}, "deadline_fired": false, "next_seq": 1,
        }))
        .unwrap();
        Located { record }
    }

    #[test]
    fn an_address_selects_the_runs_of_the_lane_it_names() {
        let feat = run("/repo", "feat-x", "active", 10).record;
        let mut trunk = run("/repo", "unused", "active", 10).record;
        trunk.scope.kind = ScopeKind::Project;
        trunk.scope.path = PathBuf::from("/repo");
        let selects =
            |raw: &str, record: &RunRecord| raw.parse::<RunAddress>().unwrap().selects(record);
        for raw in ["review#feat-x", "review#feat/x"] {
            assert!(selects(raw, &feat), "{raw}");
            assert!(!selects(raw, &trunk), "{raw}");
        }
        for raw in ["other#feat-x", "review#feat-y"] {
            assert!(!selects(raw, &feat), "{raw}");
        }
        assert!(selects("review#main", &trunk));
        assert!(!selects("review#main", &feat));
        // Trunk's lane is `main` alone: its directory and path name no lane.
        for raw in ["review#repo", "review#/repo"] {
            assert!(!selects(raw, &trunk), "{raw}");
            assert!(!selects(raw, &feat), "{raw}");
        }
    }

    #[test]
    fn an_address_several_runs_share_takes_the_most_recently_started() {
        let older = run("/repo", "feat-x", "active", 10);
        let newer = run("/repo", "feat-x", "active", 20);
        let elsewhere = run("/other", "feat-x", "active", 30);
        let farther = run("/far", "feat-x", "active", 40);
        let pick_in = |all: &[Located], root: &str| {
            let picked = pick(
                &Target::parse("review#feat-x").unwrap(),
                "review#feat-x",
                "cancel",
                Some(&workspace(root)),
                || Some(root.into()),
                all,
                None,
                None,
                &[],
            )
            .unwrap();
            let Picked::Run(index) = picked else {
                panic!("an address names one run");
            };
            all[index].record.id.clone()
        };
        let ids = |all: &[Located]| {
            all.iter()
                .map(|run| run.record.id.clone())
                .collect::<Vec<_>>()
        };
        let all = [older, newer, elsewhere, farther];
        let id = ids(&all);
        assert_eq!(
            pick_in(&all, "/repo"),
            id[1],
            "the caller's project first, then the newest"
        );
        assert_eq!(
            pick_in(&all[2..], "/repo"),
            id[3],
            "no run here: the newest of the rooms"
        );
    }

    #[test]
    fn showing_an_address_whose_runs_all_ended_takes_the_real_run_over_a_later_try() {
        let real = run("/repo", "feat-x", "done", 10);
        let mut tried = run("/repo", "feat-x", "done", 20);
        tried.record.once = true;
        tried.record.terminal_at = Some(jiff::Timestamp::from_second(30).unwrap());
        let all = [real, tried];
        let picked = pick(
            &Target::parse("review#feat-x").unwrap(),
            "review#feat-x",
            "show",
            Some(&workspace("/repo")),
            || Some("/repo".into()),
            &all,
            None,
            None,
            &[],
        )
        .unwrap();
        let Picked::Run(index) = picked else {
            panic!("an address names one run");
        };
        assert_eq!(all[index].record.id, all[0].record.id);
    }

    #[test]
    fn showing_a_workflow_name_lists_its_deployed_runs_and_never_a_tasks_inline_runs() {
        let deployed = run("/repo", "one", "active", 10);
        let mut inline = run("/repo", "two", "active", 20);
        inline.record.origin = RunOrigin::Inline;
        let all = [deployed, inline];
        let picked = pick(
            &Target::Workflow("review".into()),
            "review",
            "show",
            Some(&workspace("/repo")),
            || Some("/repo".into()),
            &all,
            None,
            None,
            &[],
        )
        .unwrap();
        let Picked::Workflow(indices) = picked else {
            panic!("a bare name shows the workflow");
        };
        assert_eq!(indices, [0]);
    }

    #[test]
    fn batch_targets_select_their_own_runs() {
        let runs = vec![
            run("/repo", "one", "done", 10),
            run("/repo", "one", "done", 20),
            run("/repo", "two", "active", 5),
            run("/repo", "two", "done", 30),
            run("/other", "three", "done", 40),
        ];
        let globals = GlobalFlags {
            mux: None,
            zellij: false,
            tmux: false,
            root: None,
            color: crate::cli::ColorWhen::Never,
        };
        let targets = RunTargets {
            globals,
            runs: Some(runs),
            home: Some(workspace("/repo")),
            rooms: RefCell::new(BTreeMap::from([(
                PathBuf::from("/other"),
                Some(workspace("/other")),
            )])),
        };
        let all = targets.runs.as_deref().unwrap();
        let mut by_id = Vec::new();
        for located in all {
            let commands = targets.commands(&located.record);
            let target = commands.target();
            let root = located.record.project_root.to_str().unwrap();
            let selected = match Target::parse(target).unwrap() {
                Target::Id(id) => {
                    by_id.push(located.record.scope.path.clone());
                    id
                }
                parsed => {
                    let picked = pick(
                        &parsed,
                        target,
                        "show",
                        Some(&workspace(root)),
                        || Some("/repo".into()),
                        all,
                        None,
                        None,
                        &[],
                    )
                    .unwrap();
                    let Picked::Run(index) = picked else {
                        panic!("{target} names one run");
                    };
                    all[index].record.id.clone()
                }
            };
            assert_eq!(selected, located.record.id, "{target}");
            let command = commands.command("show", None, None, &[]);
            assert_eq!(command.contains("--root"), root == "/other", "{command}");
            assert!(
                command.ends_with(&format!("workflow show {}", shell_command([target]))),
                "{command}"
            );
        }
        assert_eq!(
            by_id,
            [PathBuf::from("/repo/one"), PathBuf::from("/repo/two")]
        );
    }
}
