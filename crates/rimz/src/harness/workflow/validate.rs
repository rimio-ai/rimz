use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::Path;

use super::spec::{self, Cause, CheckKind, Invoke, Issue, StepKind, Wake, issue};
use super::{Definition, ScopeKind, Target};
use super::{Edge, EdgeSource};
use crate::config::definitions::LoadedDefinitions;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct NodeRow {
    pub workflow: String,
    pub node: String,
    pub summary: Option<String>,
    pub kind: String,
    pub runner: String,
    pub run: Option<String>,
    pub shell: Option<String>,
    pub agent: Option<String>,
    pub message: Option<String>,
    pub do_background: bool,
    pub edges: Vec<Edge>,
}

#[derive(Debug, Default, Serialize)]
pub struct Validation {
    pub rows: Vec<NodeRow>,
    pub warnings: Vec<Issue>,
    pub errors: Vec<Issue>,
}

pub fn validate(
    dir: &Path,
    definitions: &LoadedDefinitions,
    project_root: Option<&Path>,
) -> Validation {
    let mut report = Validation::default();
    let Some(name) = super::directory_name(dir) else {
        report.error(
            "workflow",
            format!("{}: directory needs a workflow name", dir.display()),
        );
        return report;
    };
    let spec = match super::load(dir) {
        Ok(spec) => spec,
        Err(err) => {
            let path = match &err {
                super::SpecErr::Toml { path, .. }
                | super::SpecErr::ReservedTarget { path, .. }
                | super::SpecErr::DuplicateNode { path, .. } => path.as_str(),
                _ => "workflow",
            };
            report.errors.push(Issue {
                path: path.into(),
                message: format!(
                    "{}: {}: {}",
                    crate::packs::one_line(path),
                    crate::packs::one_line(&name),
                    load_error(&err)
                ),
            });
            return report;
        }
    };
    let name = name.as_str();
    let mut report = validate_spec(dir, name, &spec, definitions, project_root);
    match crate::packs::InstalledWorkflows::load(&crate::disk::paths::agents_home()) {
        Ok(deployed) => started_workflows(&mut report, dir, name, &spec, &deployed),
        Err(error) => report.warnings.push(issue(
            "workflow",
            format!(
                "the deployed workflows could not be read, so runs steps go unchecked: {error}"
            ),
        )),
    }
    report
}

/// Warn about each workflow a `runs` step lists that its start would refuse: one no deployed
/// name leads to, or one whose scope is the project, which gets no worktree of its own; and
/// about a workflow that reaches itself through `runs` steps. These read other definitions, which
/// a run reads live at the step, so they never refuse a start: the step itself enforces them.
fn started_workflows(
    report: &mut Validation,
    dir: &Path,
    name: &str,
    spec: &Definition,
    deployed: &crate::packs::InstalledWorkflows,
) {
    let load = |workflow: &str| {
        let dir = deployed.find(workflow).ok().flatten()?;
        super::load(dir).ok()
    };
    for (node, step) in &spec.authored().steps {
        for (index, entry) in step.start.iter().enumerate() {
            let path = format!("runs.{node}.start.{index}.workflow");
            let workflow = &entry.workflow;
            match load(workflow) {
                None => report.warnings.push(issue(
                    &path,
                    format!(
                        "{workflow} is not a deployed workflow; the step fails when it starts it"
                    ),
                )),
                Some(started) if started.authored().workflow.scope == ScopeKind::Project => {
                    report.warnings.push(issue(
                        &path,
                        format!("{workflow} has scope = \"project\" and gets no worktree of its own; the step fails when it starts it"),
                    ));
                }
                Some(_) => {}
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut next: Vec<String> = started_by(spec);
    while let Some(workflow) = next.pop() {
        let leads_here = || {
            deployed
                .find(&workflow)
                .ok()
                .flatten()
                .is_some_and(|found| super::same_directory(found, dir))
        };
        if workflow == name || leads_here() {
            report.warnings.push(issue(
                "workflow",
                format!("{name} starts itself again through runs steps; each start runs one level deeper until [agents] max-workflow-depth refuses it"),
            ));
            break;
        }
        if seen.insert(workflow.clone())
            && let Some(started) = load(&workflow)
        {
            next.extend(started_by(&started));
        }
    }
}

/// The workflows a definition's `runs` steps start.
fn started_by(spec: &Definition) -> Vec<String> {
    spec.authored()
        .steps
        .values()
        .flat_map(|step| step.start.iter().map(|entry| entry.workflow.clone()))
        .collect()
}

/// Why a definition is not admitted: its file does not read or parse, or it parses and
/// validation refuses it, with every error message, one per line.
#[derive(Debug, thiserror::Error)]
pub enum Inadmissible {
    #[error(transparent)]
    Unreadable(#[from] super::SpecErr),
    #[error("{0}")]
    Refused(String),
}

/// Admit the definition in `dir` as a start does: read and parse its `workflow.toml`, then
/// validate it under the workflow's `name` against the loaded agent definitions and the
/// project root. The run views that report a waiting run admit through here; a start
/// (`engine::publish`), each advance's read (`engine::Reader::read`), `resume`, `extend`,
/// `restart`, and the signal wake run the same checks through `admit_parsed`, so they refuse
/// the same definitions.
pub fn admit(
    dir: &Path,
    name: &str,
    definitions: &LoadedDefinitions,
    project_root: Option<&Path>,
) -> Result<Definition, Inadmissible> {
    admit_parsed(dir, name, super::load(dir)?, definitions, project_root)
}

/// Admit a definition already parsed from `dir`'s text.
pub(super) fn admit_parsed(
    dir: &Path,
    name: &str,
    spec: Definition,
    definitions: &LoadedDefinitions,
    project_root: Option<&Path>,
) -> Result<Definition, Inadmissible> {
    let report = validate_spec(dir, name, &spec, definitions, project_root);
    if report.errors.is_empty() {
        return Ok(spec);
    }
    Err(Inadmissible::Refused(
        report
            .errors
            .iter()
            .map(|error| error.message.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    ))
}

/// Every validation rule over an admitted definition, as one report. A test of a refusal
/// asserts the report's whole error list, not only that an error sits at the path, so a second
/// rule firing on the same input fails it.
pub(super) fn validate_spec(
    dir: &Path,
    name: &str,
    spec: &Definition,
    definitions: &LoadedDefinitions,
    project_root: Option<&Path>,
) -> Validation {
    let mut report = Validation::default();
    if let Err(err) = crate::harness::name::validate_name(name) {
        report.error("workflow", err);
    }
    let header = &spec.authored().workflow;
    report.summary("workflow.summary", header.summary.as_deref());
    report.parses("workflow.deadline", header.deadline.as_deref(), |raw| {
        spec::parse_when(raw).map(|_| ())
    });
    if let Some(limit) = &header.limit {
        if limit.max_parallel.is_none() && limit.stagger.is_none() {
            report.error("workflow.limit", "set max-parallel or stagger");
        }
        report.limit("workflow.limit", limit);
    }
    if !spec
        .authored()
        .checks
        .contains_key(&spec.authored().workflow.start)
        && !spec
            .authored()
            .steps
            .contains_key(&spec.authored().workflow.start)
    {
        report.error(
            "workflow.start",
            format!(
                "{} must name a check or a step",
                spec.authored().workflow.start
            ),
        );
    }
    if let Some(target) = &spec.authored().workflow.on.failed {
        report.failure_target(spec, "workflow.on.failed", target);
    }
    for (node, check) in &spec.authored().checks {
        let path = format!("{}.{node}", check.table.word());
        report.node_name(&path, node);
        if check.kind().is_none() {
            report.error(&path, "set exactly one of run or shell");
        }
        report.check_values(&path, check);
        let invoke = match check.kind() {
            Some(CheckKind::Test(invoke) | CheckKind::Script(invoke)) => Some(invoke),
            _ => None,
        };
        report.invoke(dir, &path, invoke);
        if matches!(check.kind(), Some(CheckKind::Test(_))) {
            for outcome in ["pass", "fail"] {
                if !check.on.contains_key(outcome) {
                    report.error(
                        &format!("{path}.on.{outcome}"),
                        "a test check requires both on.pass and on.fail",
                    );
                }
            }
        }
        if matches!(
            check.kind(),
            Some(CheckKind::Script(_) | CheckKind::Judge(_))
        ) && check.on.is_empty()
        {
            report.error(
                &format!("{path}.on"),
                format!(
                    "a {} check requires an on table that routes its answers",
                    check.table.word()
                ),
            );
        }
        if matches!(check.kind(), Some(CheckKind::Judge(_))) && check.prompt_file.is_none() {
            report.error(
                &format!("{path}.prompt-file"),
                "a judge check requires prompt-file",
            );
        }
        let condition = matches!(check.kind(), Some(CheckKind::Condition));
        let sleep = check.is_sleep();
        if condition {
            report.condition_fields(&path, check, project_root);
        }
        if sleep {
            if let Some(raw) = &check.sleep {
                match crate::harness::duration::duration(raw) {
                    Ok(duration) if duration.is_zero() => {
                        report.error(&format!("{path}.sleep"), "sleep must be nonzero")
                    }
                    Err(error) => report.error(&format!("{path}.sleep"), error),
                    Ok(_) => {}
                }
            }
            match check.then.as_deref() {
                None | Some("@wait") => report.error(
                    &format!("{path}.then"),
                    "a sleep requires then routing away from @wait",
                ),
                Some(target) => report.target(spec, &format!("{path}.then"), target),
            }
            report.condition_terms(&path, check, project_root);
        }
        if let Some(CheckKind::Judge(agent)) = check.kind() {
            if check.summary.is_none() {
                report.error(
                    &format!("{path}.summary"),
                    "a judge check requires a one-line summary of what it reviews; add summary = \"...\"",
                );
            }
            report.agent_fields(dir, &path, agent, check.prompt_file.as_deref(), definitions);
        }
        let edges = spec.edges(node);
        if !sleep {
            report.requires_timeout(&path, check.table.word(), check.timeout.as_deref());
        }
        for (outcome, route) in &check.on {
            let path = format!("{path}.on.{outcome}");
            report.outcome_name(&path, outcome);
            if outcome == "failed" || Cause::parse(outcome).is_some() {
                report.failure_target(spec, &path, route);
            } else {
                report.target(spec, &path, route);
            }
        }
        report.rows.push(NodeRow {
            workflow: name.into(),
            node: node.clone(),
            summary: check.summary.clone(),
            kind: check.table.word().into(),
            runner: match check.kind() {
                Some(CheckKind::Test(Invoke::Run(_)) | CheckKind::Script(Invoke::Run(_))) => "run",
                Some(CheckKind::Test(Invoke::Shell(_)) | CheckKind::Script(Invoke::Shell(_))) => {
                    "shell"
                }
                Some(CheckKind::Condition) => "condition",
                Some(CheckKind::Sleep) => "sleep",
                _ => "agent",
            }
            .into(),
            run: check.run.clone(),
            shell: check.shell.clone(),
            agent: check.agent.clone(),
            message: None,
            do_background: do_background(check.agent.as_deref(), definitions).unwrap_or(false),
            edges,
        });
    }
    for (node, step) in &spec.authored().steps {
        let path = format!("{}.{node}", step.table.word());
        report.node_name(&path, node);
        if step.kind().is_none() {
            report.error(&path, "set exactly one of run or shell");
        }
        let agent = matches!(step.kind(), Some(StepKind::Agent(_)));
        let message = matches!(step.kind(), Some(StepKind::Message(_)));
        // A runs step ends where an agent step does.
        let ends_like_agent = agent || matches!(step.kind(), Some(StepKind::Runs(_)));
        report.step_values(&path, step);
        if let Some(StepKind::Runs(entries)) = step.kind() {
            let prompts = entries.iter().enumerate().map(|(index, entry)| {
                (
                    format!("{path}.start.{index}.prompt-file"),
                    &entry.prompt_file,
                )
            });
            for (field, prompt) in
                std::iter::once((format!("{path}.prompt-file"), &step.prompt_file)).chain(prompts)
            {
                if let Some(prompt) = prompt
                    && let Err(error) = spec::confined_file(dir, prompt)
                {
                    report.error(&field, error);
                }
            }
        }
        if let Some(file) = &step.system_prompt_file
            && let Err(error) = spec::confined_file(dir, file)
        {
            report.error(&format!("{path}.system-prompt-file"), error);
        }
        if agent && step.prompt_file.is_none() {
            report.error(
                &format!("{path}.prompt-file"),
                "an agent step requires prompt-file",
            );
        }
        if step.table == spec::StepTable::Command {
            report.requires_timeout(&path, step.table.word(), step.timeout.as_deref());
        }
        let invoke = match step.kind() {
            Some(StepKind::Command(invoke)) => Some(invoke),
            _ => None,
        };
        report.invoke(dir, &path, invoke);
        if let Some(StepKind::Message(target)) = step.kind() {
            if let Err(error) = message_target(target) {
                report.error(&format!("{path}.message"), error);
            }
            report.prompt(dir, &path, step.prompt_file.as_deref());
            message_then(&mut report, spec, &path, &step.then);
        }
        let layout = if let Some(StepKind::Agent(agent)) = step.kind() {
            report.prompt(dir, &path, step.prompt_file.as_deref());
            let judged = step.lifecycle().is_turn() || step.rest_check.is_some();
            match step_layout(dir, agent, judged, definitions, project_root) {
                Ok(layout) => Some(layout),
                Err(error) => {
                    report.error(&format!("{path}.agent"), error);
                    None
                }
            }
        } else {
            None
        };
        let do_background = layout.as_ref().and_then(|layout| {
            let leader = crate::harness::spec::prompt_leader(layout).ok()?;
            let cell = layout.agent_cells().nth(leader)?;
            let adapter = crate::agents::find_definition(&cell.kind)?;
            Some(
                adapter
                    .concern_coverage(crate::agents::IntegrationConcern::BackgroundParking)
                    .is_wired(),
            )
        });
        let rest_check = step.rest_check.as_deref();
        if (step.lifecycle().is_turn() || rest_check.is_some()) && do_background == Some(false) {
            report.warnings.push(issue(&path, "step adapter has no background reporting; a turn end may finish the attempt while provider background work remains"));
        }
        if !message && step.then.is_empty() {
            report.error(
                &format!("{path}.then"),
                if ends_like_agent {
                    "then must name a check, @done, or @failed"
                } else {
                    "then must name a check"
                },
            );
        }
        let ends_run = ends_like_agent
            && matches!(step.then.as_slice(), [target] if matches!(target.as_str(), "@done" | "@failed"));
        if !message
            && !ends_run
            && step
                .then
                .iter()
                .any(|target| !spec.authored().checks.contains_key(target))
        {
            report.error(
                &format!("{path}.then"),
                if ends_like_agent {
                    "then must name a check, @done, or @failed, never a step"
                } else {
                    "then must name a check, never a step or @done"
                },
            );
        }
        if let Some(checks) = rest_check {
            let path = format!("{path}.rest-check");
            if step.lifecycle().is_turn() {
                report.error(
                    &path,
                    "a turn is judged at its turn end; rest-check is a session's field",
                );
            } else if checks.is_empty() {
                report.error(&path, "rest-check must list at least one check");
            } else {
                let nodes = &spec.authored().checks;
                for entry in checks
                    .iter()
                    .filter(|entry| nodes.get(*entry).is_none_or(spec::Check::is_sleep))
                {
                    report.error(
                        &path,
                        format!(
                            "rest-check lists only check nodes (test, script, judge, condition); {entry} is not one"
                        ),
                    );
                }
            }
        }
        for (outcome, target) in [("asked", &step.on.asked), ("errored", &step.on.errored)] {
            let Some(target) = target else {
                continue;
            };
            report.target(spec, &format!("{path}.on.{outcome}"), target);
            if target == "@wait" {
                report.error(&format!("{path}.on.{outcome}"), "only checks can wait");
            }
        }
        let failures = step.on.failed.iter().map(|target| ("failed", target));
        for (outcome, target) in failures.chain(
            step.on
                .causes
                .iter()
                .map(|(cause, target)| (cause.as_str(), target)),
        ) {
            report.failure_target(spec, &format!("{path}.on.{outcome}"), target);
        }
        report.rows.push(NodeRow {
            workflow: name.into(),
            node: node.clone(),
            summary: step.summary.clone(),
            kind: step.table.word().into(),
            runner: match step.kind() {
                Some(StepKind::Command(Invoke::Run(_))) => "run",
                Some(StepKind::Command(Invoke::Shell(_))) => "shell",
                Some(StepKind::Message(_)) => "message",
                Some(StepKind::Runs(_)) => "workflow",
                Some(StepKind::Agent(_)) | None => "agent",
            }
            .into(),
            run: step.run.clone(),
            shell: step.shell.clone(),
            agent: step.agent.clone(),
            message: step.message.clone(),
            do_background: do_background.unwrap_or(false),
            edges: spec.edges(node),
        });
    }
    if !crate::config::MachineConfig::load_lenient()
        .resume
        .auto_continue
    {
        // A judge's timeout runs through a limit, so only a step waits for you.
        for row in &report.rows {
            if row.agent.is_some() && row.kind == "agent" {
                let message =
                    "auto-continue is off; a step paused on a provider limit waits for you";
                let path = format!("{}.{}", row.kind, row.node);
                report.warnings.push(issue(&path, message));
            }
        }
    }
    for (node, step) in &spec.authored().steps {
        if step.max_visits.is_none()
            && cycles_to(spec, node, |name| {
                !spec
                    .authored()
                    .steps
                    .get(name)
                    .is_some_and(|step| step.max_visits.is_some())
            })
        {
            report.error(
                &format!("{}.{node}", step.table.word()),
                "cycle through steps has no max-visits bound",
            );
        }
    }
    for (node, check) in &spec.authored().checks {
        if !spec
            .edges(node)
            .iter()
            .any(|edge| edge.outcome != "deadline" && edge.target == Target::Wait)
            && cycles_to(spec, node, |name| {
                spec.authored().checks.contains_key(name)
                    && !spec
                        .edges(name)
                        .iter()
                        .any(|edge| edge.outcome != "deadline" && edge.target == Target::Wait)
            })
        {
            report.error(
                &format!("{}.{node}", check.table.word()),
                "check-only cycle has no @wait",
            );
        }
    }
    returning_failures(&mut report, spec);
    for issue in report.errors.iter_mut().chain(&mut report.warnings) {
        issue.message = format!("{}: {}", crate::packs::one_line(name), issue.message);
    }
    let walk = spec.walk();
    let order = walk
        .nodes
        .into_iter()
        .map(|node| node.node)
        .chain(walk.unreachable)
        .enumerate()
        .map(|(index, node)| (node, index))
        .collect::<BTreeMap<_, _>>();
    report.rows.sort_by_key(|row| order[&row.node]);
    report
}

impl Validation {
    fn error(&mut self, path: &str, message: impl Display) {
        self.errors.push(issue(path, message));
    }

    /// Refuse an optional value its parser rejects, at the value's own path.
    fn parses<T: ?Sized, E: Display>(
        &mut self,
        path: &str,
        value: Option<&T>,
        parse: impl FnOnce(&T) -> Result<(), E>,
    ) {
        if let Some(error) = value.and_then(|value| parse(value).err()) {
            self.error(path, error);
        }
    }

    fn summary(&mut self, path: &str, summary: Option<&str>) {
        self.parses(path, summary, |text| {
            if text.trim().is_empty() || text.contains(['\n', '\r']) {
                Err("a summary is one nonempty line")
            } else {
                Ok(())
            }
        });
    }

    /// A command, test, script, judge or condition bounds how long the run stays at it.
    fn requires_timeout(&mut self, path: &str, kind: &str, timeout: Option<&str>) {
        if timeout.is_none() {
            self.error(
                &format!("{path}.timeout"),
                format!("a {kind} requires timeout"),
            );
        }
    }

    fn duration(&mut self, path: &str, raw: Option<&str>) {
        self.parses(path, raw, |raw| {
            crate::harness::duration::duration(raw).map(|_| ())
        });
    }

    /// A nonzero duration, as a hold or a stagger must be.
    fn nonzero(&mut self, path: &str, raw: Option<&str>, zero: &str) {
        self.parses(path, raw, |raw| {
            match crate::harness::duration::duration(raw) {
                Ok(duration) if duration.is_zero() => Err(zero.to_owned()),
                Ok(_) => Ok(()),
                Err(error) => Err(error.to_string()),
            }
        });
    }

    fn limit(&mut self, path: &str, limit: &crate::harness::throttle::Limit) {
        if limit.max_parallel == Some(0) {
            self.error(&format!("{path}.max-parallel"), "must be at least 1");
        }
        self.nonzero(
            &format!("{path}.stagger"),
            limit.stagger.as_deref(),
            "must be greater than zero",
        );
    }

    /// A test, script, or command's one invocation: an argv that resolves, or shell text.
    fn invoke(&mut self, dir: &Path, path: &str, invoke: Option<Invoke<'_>>) {
        match invoke {
            Some(Invoke::Run(run)) => {
                if let Err(error) = spec::resolve_argv(dir, run) {
                    self.error(&format!("{path}.run"), error);
                }
            }
            Some(Invoke::Shell(shell)) if shell.trim().is_empty() => {
                self.error(&format!("{path}.shell"), "set a nonempty shell command");
            }
            Some(Invoke::Shell(_)) | None => {}
        }
    }

    fn wakes(
        &mut self,
        path: &str,
        wakes: Option<&Vec<Wake>>,
        parse: fn(&Wake) -> Result<spec::Subscription, super::SpecErr>,
    ) {
        for (index, wake) in wakes.into_iter().flatten().enumerate() {
            if let Err(error) = parse(wake) {
                self.error(&format!("{path}.{index}"), error);
            }
        }
    }

    /// The values a check's own fields must hold, beyond what its kind table admits.
    fn check_values(&mut self, path: &str, check: &spec::Check) {
        let condition = matches!(check.kind(), Some(CheckKind::Condition));
        let sleep = check.is_sleep();
        self.summary(&format!("{path}.summary"), check.summary.as_deref());
        self.duration(&format!("{path}.timeout"), check.timeout.as_deref());
        self.parses(
            &format!("{path}.admission.window"),
            check.window.as_deref(),
            |raw| spec::parse_window(raw).map(|_| ()),
        );
        self.wakes(
            &format!("{path}.wake"),
            check.wake.as_ref(),
            Wake::subscription,
        );
        for (index, wake) in check.wake.iter().flatten().enumerate() {
            if wake.prompt().is_some() {
                self.error(
                    &format!("{path}.wake.{index}.prompt"),
                    "a prompt is only for an agent's subscribe binding",
                );
            }
        }
        let outcomes = check
            .cases
            .iter()
            .map(|case| case.outcome.as_str())
            .chain(check.else_outcome.as_deref())
            .collect::<BTreeSet<_>>();
        for outcome in check.on.keys() {
            let raised = outcome == "failed"
                || Cause::parse(outcome)
                    .is_some_and(|cause| Cause::raised_by(check.table.word()).contains(&cause));
            let engine = spec::reserved(outcome) && !raised && !(condition && outcome == "unknown");
            let dead = condition
                && !outcomes.contains(outcome.as_str())
                && !raised
                && outcome != "unknown";
            if engine || dead {
                self.error(
                    &format!("{path}.on.{outcome}"),
                    "dead route: this check cannot answer that outcome",
                );
            }
        }
        for (index, case) in check.cases.iter().enumerate() {
            let case_path = format!("{path}.cases.{index}.for");
            self.nonzero(&case_path, case.hold.as_deref(), "for must be nonzero");
            if case.hold.is_some() && check.on.get(&case.outcome).is_some_and(|to| to == "@wait") {
                self.error(&case_path, "a held case must route away from @wait");
            }
        }
        if sleep {
            self.parses(&format!("{path}.for"), check.hold.as_deref(), |raw| {
                let hold = crate::harness::duration::duration(raw).map_err(|e| e.to_string())?;
                if hold.is_zero() {
                    return Err("for must be nonzero".to_owned());
                }
                if check.when.is_none() {
                    return Err("for requires when".into());
                }
                if check
                    .sleep
                    .as_deref()
                    .and_then(|sleep| crate::harness::duration::duration(sleep).ok())
                    .is_some_and(|sleep| hold >= sleep)
                {
                    return Err("for must be shorter than sleep".into());
                }
                Ok(())
            });
        }
        if condition || sleep {
            self.parses(
                &format!("{path}.provider"),
                check.provider.as_ref(),
                |provider| {
                    crate::agents::find_definition(provider.as_str())
                        .map(|_| ())
                        .ok_or_else(|| format!("unknown provider {provider}"))
                },
            );
            let window = check
                .condition_cases()
                .iter()
                .filter_map(|case| crate::harness::when::WhenExpr::parse(&case.when).ok())
                .any(|expr| expr.terms().any(|term| term.key.starts_with("window.")));
            if check.provider.is_some() && !window {
                self.error(
                    &format!("{path}.provider"),
                    "provider requires a window term",
                );
            }
            if check.account.is_some() && check.provider.is_none() {
                self.error(&format!("{path}.account"), "account requires provider");
            }
        }
    }

    /// The values a step's own fields must hold, beyond what its kind table admits.
    fn step_values(&mut self, path: &str, step: &spec::Step) {
        let agent = matches!(step.kind(), Some(StepKind::Agent(_)));
        let lifecycle = step.lifecycle();
        self.summary(&format!("{path}.summary"), step.summary.as_deref());
        self.duration(&format!("{path}.timeout"), step.timeout.as_deref());
        if step.max_visits == Some(0) {
            self.error(&format!("{path}.max-visits"), "must be at least 1");
        }
        self.parses(
            &format!("{path}.admission.window"),
            step.window.as_deref(),
            |raw| spec::parse_window(raw).map(|_| ()),
        );
        if let Some(limit) = &step.limit {
            self.limit(&format!("{path}.admission"), limit);
        }
        self.parses(&format!("{path}.budget"), step.budget.as_deref(), |raw| {
            raw.parse::<crate::harness::budget::BudgetSpec>()
                .map(|_| ())
        });
        self.parses(
            &format!("{path}.worktree"),
            step.worktree.as_deref(),
            |name| {
                if name.is_empty() {
                    return Ok(());
                }
                crate::worktree::parse_requested_name(name).map(|_| ())
            },
        );
        if step
            .session
            .as_ref()
            .is_some_and(|session| session.as_str().trim().is_empty())
        {
            self.error(
                &format!("{path}.session"),
                "set a nonempty agent session id",
            );
        }
        if step.mode == Some(crate::agents::PermissionMode::Plan) {
            self.error(
                &format!("{path}.mode"),
                "plan mode cannot do a step's work; use auto, ask, or yolo",
            );
        }
        if !agent {
            return;
        }
        if step.subscribe.is_some() && lifecycle.is_turn() {
            self.error(
                &format!("{path}.subscribe"),
                "only a session receives signals; a turn ends where they would land",
            );
        }
        self.wakes(
            &format!("{path}.subscribe"),
            step.subscribe.as_ref(),
            Wake::step_subscription,
        );
    }

    fn node_name(&mut self, path: &str, node: &str) {
        if let Err(err) = crate::harness::name::validate_name(node) {
            self.error(path, err);
        }
    }

    /// Outcome keys print in human views, so they take the node-name grammar too.
    fn outcome_name(&mut self, path: &str, outcome: &str) {
        if crate::harness::name::validate_name(outcome).is_err() {
            self.error(
                path,
                "an outcome takes only ASCII letters, digits, `-`, and `_`",
            );
        }
    }

    fn condition_fields(&mut self, path: &str, check: &spec::Check, project_root: Option<&Path>) {
        let mut outcomes = BTreeSet::new();
        if let Some(outcome) = &check.else_outcome {
            self.outcome_name(&format!("{path}.else"), outcome);
            if spec::reserved(outcome) {
                self.error(&format!("{path}.else"), "choose a non-reserved outcome");
            }
            outcomes.insert(outcome.as_str());
        } else {
            self.error(&format!("{path}.else"), "a condition check requires else");
        }
        for (index, case) in check.cases.iter().enumerate() {
            let case_path = format!("{path}.cases.{index}");
            outcomes.insert(case.outcome.as_str());
            self.outcome_name(&format!("{case_path}.outcome"), &case.outcome);
            if spec::reserved(&case.outcome) {
                self.error(
                    &format!("{case_path}.outcome"),
                    "choose a non-reserved outcome",
                );
            }
        }
        for outcome in &outcomes {
            if !check.on.contains_key(*outcome) {
                self.error(
                    &format!("{path}.on.{outcome}"),
                    "route every case and else outcome in on",
                );
            }
        }
        if !check.on.contains_key("unknown") {
            self.error(
                &format!("{path}.on.unknown"),
                "a condition check requires on.unknown; route it to @wait to keep waiting while a term is unknown",
            );
        }
        self.condition_terms(path, check, project_root);
    }

    fn condition_terms(&mut self, path: &str, check: &spec::Check, project_root: Option<&Path>) {
        use crate::harness::when::{WhenExpr, condition::condition_stages};

        let cases = check.condition_cases();
        let when_path = |index| {
            if check.is_sleep() {
                format!("{path}.when")
            } else {
                format!("{path}.cases.{index}.when")
            }
        };
        let mut expressions = Vec::new();
        for (index, case) in cases.iter().enumerate() {
            match WhenExpr::parse(&case.when) {
                Ok(expression) => expressions.push((index, expression)),
                Err(error) => self.error(&when_path(index), error),
            }
        }
        let window = expressions.iter().any(|(_, expression)| {
            expression
                .terms()
                .any(|term| term.key.starts_with("window."))
        });
        if check.provider.is_none() && window {
            self.error(&format!("{path}.provider"), "window terms require provider");
        }
        if !expressions
            .iter()
            .any(|(_, expression)| expression.terms().any(|term| term.team_stage().is_some()))
        {
            return;
        }
        let Some(root) = project_root else {
            self.warnings.push(issue(
                path,
                "stage names were not checked: validate from the project's workspace",
            ));
            return;
        };
        let stages = match condition_stages(root) {
            Ok(stages) => stages,
            Err(error) => {
                self.error(path, error);
                return;
            }
        };
        for (index, _) in expressions {
            if let Err(error) = WhenExpr::parse_with_stages(&cases[index].when, Some(&stages)) {
                self.error(&when_path(index), error);
            }
        }
    }

    fn target(&mut self, spec: &Definition, path: &str, target: &str) {
        if !matches!(target, "@wait" | "@done" | "@failed")
            && !spec.authored().checks.contains_key(target)
            && !spec.authored().steps.contains_key(target)
        {
            self.error(path, format!("unknown target {target}"));
        }
    }

    fn failure_target(&mut self, spec: &Definition, path: &str, target: &str) {
        if target == "@wait" {
            self.error(
                path,
                "a failure route cannot wait; route it to a node, @done, or @failed",
            );
            return;
        }
        self.target(spec, path, target);
    }

    fn agent_fields(
        &mut self,
        dir: &Path,
        path: &str,
        agent: &str,
        prompt: Option<&str>,
        definitions: &LoadedDefinitions,
    ) {
        if definitions.failed.contains_key(agent) {
            self.error(
                &format!("{path}.agent"),
                format!(
                    "broken definition for {agent}: {:?}",
                    definitions.failed[agent]
                ),
            );
        } else if let Err(err) =
            crate::harness::spec::resolve_profile(agent, &definitions.agent_profiles)
        {
            self.error(&format!("{path}.agent"), err);
        }
        self.prompt(dir, path, prompt);
    }

    fn prompt(&mut self, dir: &Path, path: &str, prompt: Option<&str>) {
        if let Some(prompt) = prompt
            && let Err(err) = spec::confined_file(dir, prompt)
        {
            self.error(&format!("{path}.prompt-file"), err);
        }
    }
}

/// A load error's text on one line, except a TOML parser excerpt, which keeps its lines with each
/// line escaped on its own; the path and the parser's message, which can quote a key, stay on one
/// line.
fn load_error(err: &super::SpecErr) -> String {
    let super::SpecErr::Toml { path, source } = err else {
        return crate::packs::one_line(&err.to_string());
    };
    let message = source.message();
    let shown = source.to_string();
    let excerpt = shown
        .trim_end()
        .strip_suffix(message.trim_end())
        .unwrap_or_default()
        .split('\n')
        .map(crate::packs::one_line)
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{}: {excerpt}{}",
        crate::packs::one_line(path),
        crate::packs::one_line(message)
    )
}

/// A message step names one living agent: `@handle` or `@handle#channel`, never a person.
fn message_target(target: &str) -> Result<(), String> {
    if !target.starts_with('@') || target.contains(':') {
        return Err(format!(
            "message must be an agent address such as @planner or @planner#feat-x, not {target}"
        ));
    }
    let (selector, _) =
        crate::address::parse_selector(target).map_err(|error| error.to_string())?;
    match selector.as_str() {
        "user" => Err("@user is not an agent; a message step hands work to an agent".into()),
        "me" => Err("@me names the caller, and a workflow run has none; name the agent".into()),
        _ => Ok(()),
    }
}

/// A message step's `then` names exactly one target: any node, `@done`, or `@failed`.
fn message_then(report: &mut Validation, spec: &Definition, path: &str, then: &[String]) {
    let path = format!("{path}.then");
    let [target] = then else {
        report.error(
            &path,
            "a message step's then names exactly one node, @done, or @failed",
        );
        return;
    };
    if matches!(target.as_str(), "@wait" | "@user") {
        report.error(
            &path,
            "a message step's then names a node, @done, or @failed",
        );
        return;
    }
    report.target(spec, &path, target);
}

fn step_layout(
    dir: &Path,
    agent: &str,
    judged: bool,
    definitions: &LoadedDefinitions,
    project_root: Option<&Path>,
) -> anyhow::Result<crate::harness::spec::LayoutSpec> {
    for cell in crate::harness::spec::parse_layout_structure(agent)?.cells() {
        if let Some(paths) = definitions.failed.get(cell) {
            anyhow::bail!("broken definition for {cell}: {paths:?}");
        }
    }
    let mut machine = (*crate::config::MachineConfig::load_lenient()).clone();
    machine
        .agents
        .profiles
        .clone_from(&definitions.agent_profiles);
    machine.agents.teams.clone_from(&definitions.teams);
    let effective = crate::config::effective::load(&machine, project_root.unwrap_or(dir))?;
    let resolved = crate::harness::plan::resolve_launch(
        &effective,
        crate::config::effective::ProfileScope::Agents,
        &machine.agents.commands,
        Some(agent),
        &crate::config::Selection::new(&machine.tiers),
    )?;
    // A team has no one turn end or rest to judge, so it runs only in a session that judges
    // neither: one with no rest check, whose attempt lasts until the leader's session ends.
    if resolved.team_name.is_some() && judged {
        anyhow::bail!(
            "a team runs only in a session with no rest-check; set lifecycle = \"session\" and \
             remove rest-check"
        );
    }
    if resolved.layout.agent_cells().next().is_none() {
        anyhow::bail!("step layout needs a prompt leader; add an agent cell");
    }
    crate::harness::spec::prompt_leader(&resolved.layout)
        .map_err(|error| anyhow::anyhow!("{error}; choose an unambiguous prompt leader"))?;
    Ok(resolved.layout)
}

/// `None` when the profile does not resolve; `agent_fields` reports that error.
fn do_background(agent: Option<&str>, definitions: &LoadedDefinitions) -> Option<bool> {
    let profile =
        crate::harness::spec::resolve_profile(agent?, &definitions.agent_profiles).ok()?;
    let adapter = crate::agents::find_definition(profile.kind.as_str())?;
    Some(
        adapter
            .concern_coverage(crate::agents::IntegrationConcern::BackgroundParking)
            .is_wired(),
    )
}

/// R10: a node's resolved `visits` or `capacity` route must not lead the run back to it, since
/// neither failure counts a visit and the run would come back to the same failure.
fn returning_failures(report: &mut Validation, spec: &Definition) {
    let tables = spec
        .authored()
        .steps
        .iter()
        .map(|(node, step)| (node, step.table.word()))
        .chain(
            spec.authored()
                .checks
                .iter()
                .map(|(node, check)| (node, check.table.word())),
        );
    let mut refused = BTreeSet::new();
    for (node, table) in tables {
        for cause in [Cause::Visits, Cause::Capacity] {
            let fires = spec.edges(node).iter().any(|edge| {
                edge.outcome == cause.word() && edge.fires != super::Fireability::Never
            });
            if !Cause::raised_by(table).contains(&cause) || !fires {
                continue;
            }
            let (target, source) = spec.failure_route(node, cause);
            let Some(start) = target.node() else {
                continue;
            };
            if !reaches(spec, start, node) {
                continue;
            }
            let path = match source {
                EdgeSource::WorkflowFailed => "workflow.on.failed".to_owned(),
                EdgeSource::NodeFailed => format!("{table}.{node}.on.failed"),
                _ => format!("{table}.{node}.on.{}", cause.word()),
            };
            if refused.insert(path.clone()) {
                report.error(
                    &path,
                    format!(
                        "the {} route out of {node} leads back to {node}; it counts no visit, so route it where the run cannot return",
                        cause.word()
                    ),
                );
            }
        }
    }
}

/// Whether some fireable route from `from` leads to `to`. A `deadline` route is not followed:
/// it fires once per deadline grant, so a return through it is bounded.
fn reaches(spec: &Definition, from: &str, to: &str) -> bool {
    let mut pending = vec![from.to_owned()];
    let mut seen = BTreeSet::new();
    while let Some(node) = pending.pop() {
        if node == to {
            return true;
        }
        if !seen.insert(node.clone()) {
            continue;
        }
        for edge in spec.resolved_edges(&node).unwrap_or_default() {
            if edge.outcome == "deadline" || edge.fires == super::Fireability::Never {
                continue;
            }
            if let Some(target) = edge.target.node() {
                pending.push(target.to_owned());
            }
        }
    }
    false
}

fn cycles_to(spec: &Definition, start: &str, allowed: impl Fn(&str) -> bool) -> bool {
    let mut pending = vec![start.to_owned()];
    let mut seen = BTreeSet::new();
    while let Some(node) = pending.pop() {
        if !seen.insert(node.clone()) {
            continue;
        }
        for edge in spec.resolved_edges(&node).unwrap_or_default() {
            if edge.outcome == "deadline" {
                continue;
            }
            let target = edge.target.as_str().to_owned();
            if !allowed(&target) {
                continue;
            }
            if target == start {
                return true;
            }
            pending.push(target);
        }
    }
    false
}
