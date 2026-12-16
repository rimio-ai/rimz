//! Managed-worktree entry refusal and protection facts shared by launch front ends.

use super::{Interaction, Notice, shell_command};
use crate::harness::worktree_entry::WorktreeEntry;
use crate::theme::fmt::rel_age;
use crate::worktree::{LandedVerdict, WorktreeMarker};
use anyhow::{Context, Result};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryRefusal {
    name: String,
    facts: Vec<String>,
    existing: Vec<String>,
    resume: Option<Vec<String>>,
}

impl EntryRefusal {
    pub fn new(
        name: impl Into<String>,
        facts: Vec<String>,
        existing: Vec<String>,
        resume: Option<Vec<String>>,
    ) -> Self {
        Self {
            name: name.into(),
            facts,
            existing,
            resume,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn facts(&self) -> &[String] {
        &self.facts
    }

    pub fn existing(&self) -> &[String] {
        &self.existing
    }

    pub fn resume(&self) -> Option<&[String]> {
        self.resume.as_deref()
    }
}

impl std::fmt::Display for EntryRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let resume = self
            .resume
            .as_deref()
            .map(|argv| {
                format!(
                    "resume with `{}`, or ",
                    shell_command(argv.iter().map(String::as_str))
                )
            })
            .unwrap_or_default();
        let existing = shell_command(self.existing.iter().map(String::as_str));
        write!(
            f,
            "worktree `{}` has work in progress; {resume}launch fresh with `{existing}`",
            self.name
        )?;
        for (index, line) in self.facts.iter().enumerate() {
            if index == 0 {
                write!(f, "\n{line}")?;
            } else {
                write!(f, "\n  {line}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for EntryRefusal {}

#[derive(Clone, Copy)]
pub enum PrintInput {
    Text,
    Stdin,
    StreamJson,
}

pub(super) enum RefusalCommands<'a> {
    /// No resume command; use `command` when supplied, else build the `--existing` spelling.
    ExistingOnly { command: Option<&'a str> },
    /// Build both the cohort resume command (targeting `channel` when recorded) and `--existing`.
    Cohort { channel: Option<&'a str> },
}

fn inspect(store: &crate::Store, path: &Path, marker: &WorktreeMarker) -> Result<WorktreeEntry> {
    let audit = store.runtime_projection(crate::RuntimeScope::Audit)?;
    Ok(crate::harness::worktree_entry::read(
        path,
        marker,
        &audit.agents,
    )?)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn enter_marked(
    store: &crate::Store,
    path: &Path,
    marker: &WorktreeMarker,
    name: &str,
    spec: &str,
    team: Option<&str>,
    prompt: Option<&str>,
    existing: bool,
    subagent_profile: bool,
    report: Option<bool>,
    refusal: RefusalCommands<'_>,
    interaction: &mut dyn Interaction,
) -> Result<()> {
    let subject = cohort_subject(spec, team);
    if existing {
        return launch_fresh(name, &subject, interaction);
    }
    let facts = inspect(store, path, marker)?;
    if !holds_work(&facts, marker, path) {
        return launch_fresh(name, &subject, interaction);
    }
    let (resume, existing) = match refusal {
        RefusalCommands::ExistingOnly {
            command: Some(command),
        } => (
            None,
            shlex::split(command).unwrap_or_else(|| vec![command.to_owned()]),
        ),
        RefusalCommands::ExistingOnly { command: None } => (
            None,
            relaunch_command_argv(
                name,
                spec,
                team,
                None,
                prompt,
                None,
                subagent_profile,
                report,
            )
            .1,
        ),
        RefusalCommands::Cohort { channel } => relaunch_command_argv(
            name,
            spec,
            team,
            channel,
            prompt,
            None,
            subagent_profile,
            report,
        ),
    };
    refuse(name, &facts, resume, existing)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check(
    workspace: &crate::ResolvedWorkspace,
    config: &crate::config::MachineConfig,
    store: &crate::Store,
    name: &str,
    spec: &str,
    team: Option<&str>,
    prompt: Option<&str>,
    existing: bool,
    existing_command: Option<&str>,
    subagent_profile: bool,
    report: Option<bool>,
    interaction: &mut dyn Interaction,
) -> Result<()> {
    let path = crate::worktree::worktree_path(
        workspace.launch_repo_root(),
        &config.agents.worktree,
        name,
    )?;
    let Some(marker) = crate::worktree::read_marker_for_worktree(&path)? else {
        return Ok(());
    };
    let alive = alive_snapshot(store, &workspace.session_name)?;
    let repo_root = workspace.launch_repo_root();
    if crate::harness::worktree_entry::occupied(&path, repo_root, &alive)? {
        return Ok(());
    }
    enter_marked(
        store,
        &path,
        &marker,
        name,
        spec,
        team,
        prompt,
        existing,
        subagent_profile,
        report,
        RefusalCommands::ExistingOnly {
            command: existing_command,
        },
        interaction,
    )
}

/// Whether the checkout at `path` holds work a launch must not enter without `--existing`:
/// uncommitted files, or a HEAD that neither the landed comparison (its base branch or the
/// trunk), nor its branch's upstream, nor the PR head the tree was checked out at contains. A
/// landed verdict Git could not reach counts as not landed.
fn holds_work(facts: &WorktreeEntry, marker: &WorktreeMarker, path: &Path) -> bool {
    facts.status.dirty()
        || (facts.status.landed != LandedVerdict::Landed
            && !crate::worktree::head_is_published(path, marker))
}

fn facts_lines(name: &str, facts: &WorktreeEntry) -> Vec<String> {
    let now = jiff::Timestamp::now();
    let activity = facts
        .last_activity
        .map(|at| rel_age(at, now))
        .unwrap_or_else(|| "none recorded".to_owned());
    let landed = match (
        facts.status.landed,
        facts.status.target.as_deref(),
        facts.status.ahead,
    ) {
        (LandedVerdict::Landed, Some(target), _) => format!("landed on {target}"),
        (LandedVerdict::Landed, None, _) => "landed".to_owned(),
        (LandedVerdict::Unlanded, Some(target), Some(ahead)) => {
            let commits = if ahead == 1 { "commit" } else { "commits" };
            format!("not landed ({ahead} {commits} ahead of {target})")
        }
        (LandedVerdict::Unlanded, _, _) => "not landed".to_owned(),
        (LandedVerdict::Unknown, _, _) => "landed: unknown".to_owned(),
    };
    let files = if facts.status.changed_files == 1 {
        "file"
    } else {
        "files"
    };
    vec![
        format!(
            "worktree `{name}`: created {}",
            rel_age(facts.created_at, now)
        ),
        format!("last agent activity: {activity}"),
        format!(
            "{} uncommitted {files}; {landed}",
            facts.status.changed_files
        ),
    ]
}

pub(super) fn cohort_subject(spec_display: &str, team: Option<&str>) -> String {
    match team.filter(|team| crate::harness::plan::names_team(spec_display, Some(team))) {
        Some(team) => format!("team `{team}`"),
        None => format!("`{spec_display}`"),
    }
}

fn launch_fresh(name: &str, subject: &str, interaction: &mut dyn Interaction) -> Result<()> {
    interaction.notice(Notice::Reconcile(&format!(
        "launching {subject} fresh in worktree `{name}`"
    )))
}

#[allow(clippy::too_many_arguments)]
fn relaunch_command_argv(
    name: &str,
    spec_display: &str,
    team: Option<&str>,
    channel: Option<&str>,
    prompt: Option<&str>,
    print_input: Option<PrintInput>,
    subagent_profile: bool,
    report: Option<bool>,
) -> (Option<Vec<String>>, Vec<String>) {
    let whole_team = team.filter(|team| crate::harness::plan::names_team(spec_display, Some(team)));
    let target = whole_team.map(|team| format!("{team}#{name}"));
    let resume_target = whole_team
        .zip(channel)
        .map(|(team, channel)| format!("{team}#{channel}"));
    let report_flag = report.map(|report| if report { "--report" } else { "--report=false" });
    let (mut resume, mut existing) = match target.as_deref() {
        Some(target) => {
            let mut existing = vec!["rimz", "teams", target];
            if let Some(flag) = report_flag {
                existing.push(flag);
            }
            existing.push("--existing");
            (
                vec![
                    "rimz",
                    "teams",
                    "resume",
                    resume_target.as_deref().unwrap_or(target),
                ],
                existing,
            )
        }
        None => {
            let mut existing = vec!["rimz", "agents", spec_display];
            if subagent_profile {
                existing.push("--subagent-profile");
            }
            if print_input.is_some() {
                existing.push("-p");
            }
            existing.extend(["-w", name]);
            if let Some(flag) = report_flag {
                existing.push(flag);
            }
            existing.push("--existing");
            match print_input {
                Some(PrintInput::Stdin) => existing.push("--stdin"),
                Some(PrintInput::StreamJson) => existing.extend(["--input-format", "stream-json"]),
                _ => {}
            }
            (
                vec!["rimz", "agents", spec_display, "-w", name, "--continue"],
                existing,
            )
        }
    };
    if let Some(prompt) = prompt {
        if prompt.starts_with('-') {
            let escape = if whole_team.is_some() {
                "--"
            } else {
                "--prompt"
            };
            resume.push(escape);
            existing.push(escape);
        }
        resume.push(prompt);
        existing.push(prompt);
    }
    // A cohort resume restores from `agents/`, so a subagent profile has none.
    (
        (!subagent_profile).then(|| resume.into_iter().map(str::to_owned).collect()),
        existing.into_iter().map(str::to_owned).collect(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn relaunch_commands(
    name: &str,
    spec_display: &str,
    team: Option<&str>,
    channel: Option<&str>,
    prompt: Option<&str>,
    print_input: Option<PrintInput>,
    subagent_profile: bool,
    report: Option<bool>,
) -> (Option<String>, String) {
    let (resume, existing) = relaunch_command_argv(
        name,
        spec_display,
        team,
        channel,
        prompt,
        print_input,
        subagent_profile,
        report,
    );
    (
        resume.map(|argv| shell_command(argv.iter().map(String::as_str))),
        shell_command(existing.iter().map(String::as_str)),
    )
}

fn refuse<T>(
    name: &str,
    facts: &WorktreeEntry,
    resume: Option<Vec<String>>,
    existing: Vec<String>,
) -> Result<T> {
    Err(EntryRefusal::new(name, facts_lines(name, facts), existing, resume).into())
}

fn alive_snapshot(
    store: &crate::Store,
    session: &str,
) -> Result<crate::store::snapshot::SidebarSnapshot> {
    let base = store.snapshot_cached().context("reading agent snapshot")?;
    Ok(crate::sidebar::consumer::cached_alive_snapshot(
        base,
        store.runtime_paths(),
        session,
    ))
}

pub fn explicit_removal_protections(
    repo_roots: &[&Path],
    root: Option<&Path>,
    mux: Option<crate::ids::MuxName>,
) -> crate::worktree::ProtectionSet {
    let mut protections = occupancy_protections(repo_roots, root, mux);
    if let Ok(runs) =
        crate::store::workflow_run::unended_under(&crate::disk::paths::rimz_home(), false)
    {
        for (_, run) in runs {
            protections.insert_workflow_run(&run.id, &run.checkout);
            for base in run.open_bases() {
                protections.insert_workflow_run(&run.id, &base);
            }
        }
    }
    protections
}

pub fn occupancy_protections(
    repo_roots: &[&Path],
    root: Option<&Path>,
    mux: Option<crate::ids::MuxName>,
) -> crate::worktree::ProtectionSet {
    let mut workspace_ids = std::collections::HashSet::new();
    let workspaces = repo_roots
        .iter()
        .filter_map(|repo_root| {
            match crate::workspace::WorkspaceResolver::resolve(
                repo_root,
                root.map(Path::to_path_buf),
            ) {
                Ok(workspace) => workspace_ids
                    .insert(workspace.workspace_id.clone())
                    .then_some(workspace),
                Err(err) => {
                    tracing::debug!(
                        path = %repo_root.display(), error = %err,
                        "could not resolve workspace while gathering worktree protection facts",
                    );
                    None
                }
            }
        })
        .collect::<Vec<_>>();
    runtime_protections(&workspaces, mux, crate::worktree::Occupancy::ProvenLive)
}

pub fn runtime_protections(
    workspaces: &[crate::ResolvedWorkspace],
    mux: Option<crate::ids::MuxName>,
    occupancy: crate::worktree::Occupancy,
) -> crate::worktree::ProtectionSet {
    let mut panes = Vec::new();
    let mut agents = Vec::new();
    let mut own_pane = None;
    for workspace in workspaces {
        if let Ok(mux) = crate::mux::auto_detect_backend(mux) {
            own_pane = own_pane.or_else(|| crate::mux::own_pane_id(mux));
            panes.extend(
                crate::mux::backend_for(mux)
                    .list_panes(crate::mux::PaneListOptions {
                        session_name: Some(workspace.session_name.clone()),
                        workspace_id: Some(workspace.workspace_id.clone()),
                        ..Default::default()
                    })
                    .map(|listing| listing.panes)
                    .unwrap_or_default(),
            );
        }
        let snapshot = (|| -> Result<_> {
            let paths = crate::StatePaths::for_project_root(&workspace.project_root)?;
            if crate::workspace::record::read(&paths.workspace_record).is_err() {
                return Ok(None);
            }
            let runtime = crate::RuntimePaths::for_state(&paths)?;
            crate::Store::open_existing(paths, runtime)
                .map(|store| alive_snapshot(&store, &workspace.session_name))
                .transpose()
        })()
        .ok()
        .flatten();
        if let Some(snapshot) = snapshot {
            agents.extend(std::sync::Arc::unwrap_or_clone(snapshot.agents));
        }
    }
    crate::worktree::protection_set_from_runtime(&panes, &agents, own_pane.as_ref(), occupancy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::WorktreeStatus;

    #[test]
    fn refuse_names_work_in_progress_facts_and_relaunch_commands() {
        let now = jiff::Timestamp::now();
        let entry =
            |changed_files, landed, target: Option<&str>, ahead, last_activity| WorktreeEntry {
                created_at: now,
                status: WorktreeStatus {
                    changed_files,
                    landed,
                    target: target.map(str::to_owned),
                    ahead,
                },
                last_activity,
            };
        let argv = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect();
        let dirty = refuse::<()>(
            "demo",
            &entry(2, LandedVerdict::Landed, Some("main"), Some(0), None),
            None,
            argv(&["rimz", "agents", "claude", "-w", "demo", "--existing"]),
        )
        .unwrap_err();
        let unlanded = refuse::<()>(
            "demo",
            &entry(0, LandedVerdict::Unlanded, Some("main"), Some(3), Some(now)),
            Some(argv(&["rimz", "teams", "resume", "forge#demo"])),
            argv(&["rimz", "teams", "forge#demo", "--existing"]),
        )
        .unwrap_err();
        let unknown = refuse::<()>(
            "demo",
            &entry(0, LandedVerdict::Unknown, None, None, None),
            None,
            argv(&["rimz", "agents", "claude", "-w", "demo", "--existing"]),
        )
        .unwrap_err();
        let dirty_refusal = dirty.downcast_ref::<EntryRefusal>().unwrap();
        assert_eq!(dirty_refusal.name(), "demo");
        assert_eq!(dirty_refusal.facts().len(), 3);
        assert_eq!(
            dirty_refusal.existing(),
            &["rimz", "agents", "claude", "-w", "demo", "--existing"]
        );
        assert_eq!(dirty_refusal.resume(), None);
        let unlanded_refusal = unlanded.downcast_ref::<EntryRefusal>().unwrap();
        assert_eq!(
            unlanded_refusal.resume(),
            Some(
                &[
                    "rimz".to_owned(),
                    "teams".to_owned(),
                    "resume".to_owned(),
                    "forge#demo".to_owned()
                ][..]
            )
        );
        assert!(unknown.downcast_ref::<EntryRefusal>().is_some());
        let single = refuse::<()>(
            "demo",
            &entry(1, LandedVerdict::Unlanded, Some("main"), Some(1), Some(now)),
            None,
            argv(&["rimz", "agents", "claude", "-w", "demo", "--existing"]),
        )
        .unwrap_err();
        let (dirty, unlanded, unknown, single) = (
            dirty.to_string(),
            unlanded.to_string(),
            unknown.to_string(),
            single.to_string(),
        );
        assert!(
            dirty.starts_with(
                "worktree `demo` has work in progress; launch fresh with `rimz agents claude -w demo --existing`\n"
            ) && dirty.contains("2 uncommitted files; landed on main")
                && !dirty.contains("worktree remove")
                && !dirty.contains("clean and landed"),
            "{dirty}"
        );
        assert!(
            unlanded.starts_with(
                "worktree `demo` has work in progress; resume with `rimz teams resume 'forge#demo'`, or launch fresh with `rimz teams 'forge#demo' --existing`\n"
            ) && unlanded.contains("0 uncommitted files; not landed (3 commits ahead of main)")
                && !unlanded.contains("worktree remove"),
            "{unlanded}"
        );
        assert!(
            unknown.contains("0 uncommitted files; landed: unknown"),
            "{unknown}"
        );
        assert!(
            single.contains("1 uncommitted file; not landed (1 commit ahead of main)"),
            "{single}"
        );
    }

    #[test]
    fn relaunch_commands_cover_teams_and_inline_specs() {
        assert_eq!(
            relaunch_commands(
                "topic",
                "forge",
                Some("forge"),
                Some("topic"),
                None,
                None,
                false,
                None,
            ),
            (
                Some("rimz teams resume 'forge#topic'".to_owned()),
                "rimz teams 'forge#topic' --existing".to_owned(),
            )
        );
        assert_eq!(
            relaunch_commands("topic", "claude,codex", None, None, None, None, false, None,),
            (
                Some("rimz agents 'claude,codex' -w topic --continue".to_owned()),
                "rimz agents 'claude,codex' -w topic --existing".to_owned(),
            )
        );
    }

    #[test]
    fn a_subagent_profile_launch_is_offered_no_resume_and_keeps_its_flag() {
        let print = relaunch_commands(
            "topic",
            "scout",
            None,
            None,
            Some("go"),
            Some(PrintInput::Text),
            true,
            None,
        );
        assert_eq!(
            print,
            (
                None,
                "rimz agents scout --subagent-profile -p -w topic --existing go".to_owned(),
            )
        );
        let (resume, existing) =
            relaunch_commands("topic", "scout", None, None, None, None, true, None);
        assert_eq!(resume, None);
        assert_eq!(
            existing,
            "rimz agents scout --subagent-profile -w topic --existing"
        );
    }

    #[test]
    fn team_relaunch_commands_resume_the_recorded_lane_and_existing_worktree() {
        assert_eq!(
            relaunch_commands(
                "review",
                "forge",
                Some("forge"),
                Some("triage"),
                None,
                None,
                false,
                None,
            ),
            (
                Some("rimz teams resume 'forge#triage'".to_owned()),
                "rimz teams 'forge#review' --existing".to_owned(),
            )
        );
    }

    #[test]
    fn relaunch_commands_preserve_prompt_as_one_argument() {
        for (spec, team, prompt, expected_escape) in [
            ("forge", Some("forge"), "review 'this' and $(that)", None),
            ("claude,codex", None, "review 'this' and $(that)", None),
            ("forge", Some("forge"), "--existing", Some("--")),
            ("claude,codex", None, "--existing", Some("--prompt")),
            (
                "claude,codex",
                None,
                "- Review the changes",
                Some("--prompt"),
            ),
            (
                "forge.reviewer",
                Some("forge"),
                "--existing",
                Some("--prompt"),
            ),
            (
                "forge.reviewer",
                Some("forge"),
                "- Review the changes",
                Some("--prompt"),
            ),
        ] {
            let (resume, existing) = relaunch_commands(
                "topic",
                spec,
                team,
                Some("triage"),
                Some(prompt),
                None,
                false,
                None,
            );
            for command in [resume.expect("an unflagged launch has a resume"), existing] {
                let words = shlex::split(&command).unwrap();
                assert_eq!(words.last().map(String::as_str), Some(prompt));
                if let Some(escape) = expected_escape {
                    assert_eq!(words[words.len() - 2], escape, "{command}");
                }
            }
        }
    }

    #[test]
    fn print_existing_commands_keep_prompt_as_one_argument_and_preserve_stdin_mode() {
        let prompt = "review 'this' and $(that)";
        let observed = [
            (PrintInput::Text, Some(prompt)),
            (PrintInput::Stdin, Some(prompt)),
            (PrintInput::StreamJson, None),
        ]
        .map(|(input, prompt)| {
            shlex::split(
                &relaunch_commands(
                    "demo",
                    "claude",
                    None,
                    None,
                    prompt,
                    Some(input),
                    false,
                    None,
                )
                .1,
            )
            .unwrap()
        });
        let base = ["rimz", "agents", "claude", "-p", "-w", "demo", "--existing"];
        let expected = [
            vec![prompt],
            vec!["--stdin", prompt],
            vec!["--input-format", "stream-json"],
        ]
        .map(|flags| {
            base.into_iter()
                .chain(flags)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
        assert_eq!(observed, expected);
    }

    #[test]
    fn seat_spec_relaunch_commands_and_subject_rerun_the_seat_not_the_whole_team() {
        assert_eq!(
            relaunch_commands(
                "demo",
                "forge.reviewer",
                Some("forge"),
                Some("demo"),
                None,
                None,
                false,
                None,
            ),
            (
                Some("rimz agents forge.reviewer -w demo --continue".to_owned()),
                "rimz agents forge.reviewer -w demo --existing".to_owned(),
            )
        );
        assert_eq!(
            relaunch_commands(
                "demo",
                "forge.reviewer",
                Some("forge"),
                Some("triage"),
                Some("check diff"),
                None,
                false,
                None,
            ),
            (
                Some("rimz agents forge.reviewer -w demo --continue 'check diff'".to_owned()),
                "rimz agents forge.reviewer -w demo --existing 'check diff'".to_owned(),
            )
        );
        assert_eq!(
            relaunch_commands(
                "demo",
                "forge.reviewer",
                Some("forge"),
                None,
                Some("ship"),
                Some(PrintInput::Text),
                false,
                None,
            ),
            (
                Some("rimz agents forge.reviewer -w demo --continue ship".to_owned()),
                "rimz agents forge.reviewer -p -w demo --existing ship".to_owned(),
            )
        );
        assert_eq!(
            relaunch_commands(
                "demo",
                "forge#demo",
                Some("forge"),
                Some("triage"),
                None,
                None,
                false,
                None,
            ),
            (
                Some("rimz teams resume 'forge#triage'".to_owned()),
                "rimz teams 'forge#demo' --existing".to_owned(),
            )
        );
        assert_eq!(
            cohort_subject("forge.reviewer", Some("forge")),
            "`forge.reviewer`"
        );
        assert_eq!(cohort_subject("forge", Some("forge")), "team `forge`");
        assert_eq!(cohort_subject("forge#demo", Some("forge")), "team `forge`");
    }

    #[test]
    fn relaunch_commands_keep_explicit_report_choice_on_existing_only() {
        let cases = [
            (
                "agent --report",
                relaunch_commands(
                    "demo",
                    "worker",
                    None,
                    None,
                    Some("ship"),
                    None,
                    false,
                    Some(true),
                ),
                (
                    Some("rimz agents worker -w demo --continue ship".to_owned()),
                    "rimz agents worker -w demo --report --existing ship".to_owned(),
                ),
            ),
            (
                "agent --report with prompt 'false'",
                relaunch_commands(
                    "demo",
                    "worker",
                    None,
                    None,
                    Some("false"),
                    None,
                    false,
                    Some(true),
                ),
                (
                    Some("rimz agents worker -w demo --continue false".to_owned()),
                    "rimz agents worker -w demo --report --existing false".to_owned(),
                ),
            ),
            (
                "agent --report=false",
                relaunch_commands(
                    "demo",
                    "worker",
                    None,
                    None,
                    Some("ship"),
                    None,
                    false,
                    Some(false),
                ),
                (
                    Some("rimz agents worker -w demo --continue ship".to_owned()),
                    "rimz agents worker -w demo '--report=false' --existing ship".to_owned(),
                ),
            ),
            (
                "team --report",
                relaunch_commands(
                    "demo",
                    "forge",
                    Some("forge"),
                    Some("triage"),
                    Some("ship"),
                    None,
                    false,
                    Some(true),
                ),
                (
                    Some("rimz teams resume 'forge#triage' ship".to_owned()),
                    "rimz teams 'forge#demo' --report --existing ship".to_owned(),
                ),
            ),
            (
                "team --report=false",
                relaunch_commands(
                    "demo",
                    "forge",
                    Some("forge"),
                    Some("triage"),
                    Some("ship"),
                    None,
                    false,
                    Some(false),
                ),
                (
                    Some("rimz teams resume 'forge#triage' ship".to_owned()),
                    "rimz teams 'forge#demo' '--report=false' --existing ship".to_owned(),
                ),
            ),
            (
                "unflagged carries no report flag",
                relaunch_commands(
                    "demo",
                    "worker",
                    None,
                    None,
                    Some("ship"),
                    None,
                    false,
                    None,
                ),
                (
                    Some("rimz agents worker -w demo --continue ship".to_owned()),
                    "rimz agents worker -w demo --existing ship".to_owned(),
                ),
            ),
        ];
        let observed: Vec<_> = cases
            .iter()
            .map(|(label, actual, _)| (*label, actual))
            .collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|(label, _, expected)| (*label, expected))
            .collect();
        assert_eq!(observed, expected);
    }
}
