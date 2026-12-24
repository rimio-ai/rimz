//! Shared folder- and hook-trust launch verdicts.

use crate::agents::FolderTrust;
use anyhow::Result;

#[derive(Debug, PartialEq, Eq)]
pub struct TrustNotice(String);

impl std::fmt::Display for TrustNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

const AGENT_RELAUNCH: &str = "launch from a directory the account already trusts: on `rimz agents`, `--cwd <DIR>` chooses one and dropping `--cwd` uses your own checkout";

#[derive(Clone, Copy)]
pub enum Unattended {
    Team,
    Workflow,
    Subagent,
    Agent,
}

impl std::fmt::Display for Unattended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Team => "team",
            Self::Workflow => "workflow",
            Self::Subagent => "subagent resume",
            Self::Agent => "agent-started",
        })
    }
}

/// Returns `login`'s name when it differs from (or cannot be confirmed against) the room's default
/// account for `login.kind()`, so a standalone fix command pins `--account <name>`.
pub fn non_room_account<'a>(
    workspace_record: &std::path::Path,
    project_root: &std::path::Path,
    machine: &crate::config::MachineConfig,
    login: &'a crate::agents::ProviderLogin,
) -> Option<&'a crate::ids::LoginName> {
    let room_accounts =
        crate::agents::room_accounts(workspace_record, Some(project_root), machine).ok();
    non_room_account_in(room_accounts.as_ref(), login)
}

/// Returns `login`'s name when it differs from (or cannot be confirmed against) `room_accounts`
/// for `login.kind()`, so a standalone fix command pins `--account <name>`.
pub fn non_room_account_in<'a>(
    room_accounts: Option<&crate::agents::RoomAccounts>,
    login: &'a crate::agents::ProviderLogin,
) -> Option<&'a crate::ids::LoginName> {
    room_accounts.map_or(Some(login.name()), |logins| logins.non_room_account(login))
}

pub fn preflight_hooks(
    health: Result<(), crate::agents::BirthLoginErr>,
    unattended: impl FnOnce() -> Option<Unattended>,
    fix_command: impl FnOnce() -> String,
    noticed: &mut std::collections::HashSet<crate::ids::LoginKey>,
) -> Result<Option<TrustNotice>> {
    let Err(error) = health else {
        return Ok(None);
    };
    let crate::agents::BirthLoginErr::HooksUntrusted {
        kind,
        name,
        choice: Some(choice),
        ..
    } = error
    else {
        return Err(error.into());
    };
    if let Some(context) = unattended() {
        let fix_command = fix_command();
        anyhow::bail!(
            "{context} launch refused: {kind} account `{name}` has untrusted RimZ hooks, and only the user can trust them.\nIf this blocks your task, ask the user to run `{fix_command}` once and {choice}."
        );
    }
    if noticed.insert(crate::ids::LoginKey {
        kind: kind.clone(),
        name: name.clone(),
    }) {
        let provider = crate::agents::find_definition(kind.as_str())
            .map_or(kind.as_str(), |adapter| adapter.spec().display_name);
        return Ok(Some(TrustNotice(format!(
            "rimz: {kind} account `{name}` has untrusted RimZ hooks. {provider} will ask you to trust them in the new pane: {choice}, or RimZ cannot track this agent."
        ))));
    }
    Ok(None)
}

pub fn preflight(
    kind: &str,
    cwd: &std::path::Path,
    trust: Option<FolderTrust>,
    unattended: Option<Unattended>,
) -> Result<Option<TrustNotice>> {
    let message = match trust {
        Some(FolderTrust::Restricted { key }) => {
            if matches!(unattended, Some(Unattended::Agent)) {
                anyhow::bail!(
                    "agent-started launch refused: {kind} folder `{}` is saved untrusted; ask the user to trust the folder in Codex; {AGENT_RELAUNCH}; RimZ leaves the saved decision alone",
                    key.display()
                );
            }
            let message = format!(
                "{kind} folder `{}` is saved untrusted; it will stop at its Folder access prompt on every launch; {}",
                key.display(),
                FolderTrust::RESTRICTED_FIX
            );
            if let Some(context) = unattended {
                anyhow::bail!(
                    "{context} launch refused: {message}; RimZ leaves the saved decision alone"
                );
            }
            message
        }
        Some(FolderTrust::Undecided(gap)) => {
            let covers_children = crate::agents::find_definition(kind)
                .is_none_or(|adapter| adapter.folder_trust_covers_children());
            let fix = gap.launch_fix(kind, cwd, covers_children);
            if matches!(unattended, Some(Unattended::Agent)) {
                anyhow::bail!(
                    "agent-started launch refused: {kind} has no trust decision for `{}`; the pane would stop at its folder-trust prompt with nobody watching; ask the user to {}; {AGENT_RELAUNCH}",
                    gap.key.display(),
                    fix
                );
            }
            let message = format!(
                "{kind} has no trust decision for `{}`; it will stop at its folder-trust prompt in the pane; {}",
                gap.key.display(),
                fix
            );
            if matches!(unattended, Some(Unattended::Subagent)) {
                anyhow::bail!("subagent resume refused: {message}");
            }
            message
        }
        Some(FolderTrust::Decided) | None => return Ok(None),
    };
    Ok(Some(TrustNotice(format!("rimz: {message}"))))
}

pub(super) fn preflight_supervised_dir(
    adapter: &crate::agents::AgentDefinition,
    login: &crate::agents::ProviderLogin,
    login_env: &std::collections::BTreeMap<String, String>,
    cwd: &std::path::Path,
    repo_root: Option<&std::path::Path>,
) -> std::result::Result<(), crate::agents::LaunchDirRefusal> {
    use crate::agents::{LaunchDirMode, LaunchDirRefusal};
    let mode = LaunchDirMode::Supervised;
    match crate::agents::preflight_launch_dir(adapter, cwd, repo_root, login_env, mode) {
        Err(LaunchDirRefusal::Undecided { kind, dir, key, .. }) if !login.is_default() => {
            let name = login.name();
            Err(LaunchDirRefusal::Undecided {
                kind,
                account: Some(name.clone()),
                dir,
                key,
                fix: format!(
                    "answer {kind}'s folder-trust prompt there once on account `{name}`: \
                     run `rimz agents {kind} --account {name}` there"
                ),
            })
        }
        verdict => verdict,
    }
}

/// One problem a workflow launch's trust read found, with its fix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TrustProblem {
    text: String,
    /// Whether the user clears it in place (hooks, folder trust), so a run waits on it; the
    /// rest (the home directory as checkout, an unsupported lifecycle, a missing account home)
    /// end the attempt.
    clearable: bool,
}

/// A workflow launch refused on trust, with every problem the read found.
#[derive(Debug)]
pub struct TrustRefusal(pub(super) Vec<TrustProblem>);

impl TrustRefusal {
    /// The problems with their fixes, as a trust wait's detail.
    pub fn detail(&self) -> String {
        let texts: Vec<_> = self.0.iter().map(|problem| problem.text.as_str()).collect();
        texts.join("; ")
    }

    pub fn clearable(&self) -> bool {
        self.0.iter().all(|problem| problem.clearable)
    }
}

impl std::fmt::Display for TrustRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "workflow launch refused: {}", self.detail())
    }
}

impl std::error::Error for TrustRefusal {}

/// The launch recipe that judges a workflow cell: the supervised leader, or the layout recipe
/// (a companion, or a leader that is a loop task's or a team's session).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrustRecipe {
    Supervised,
    Layout,
}

/// The trust read of one workflow cell under `recipe`, from the typed sources its launch
/// reads. `folder` is the directory the cell starts in with the recipe's project hint, or
/// `None` when that directory does not exist yet. An undecided folder refuses the supervised
/// leader only: the layout recipe launches past it with a notice.
pub(super) fn workflow_problems(
    recipe: TrustRecipe,
    adapter: &crate::agents::AgentDefinition,
    login: &crate::agents::ProviderLogin,
    folder: Option<(&std::path::Path, Option<&std::path::Path>)>,
    hook_fix: impl FnOnce() -> String,
) -> Vec<TrustProblem> {
    use crate::agents::{HookPreflightErr, LaunchDirRefusal};
    let kind = adapter.spec().kind;
    let env = login.env(&crate::agents::ambient_env());
    let mut problems = Vec::new();
    match recipe {
        TrustRecipe::Supervised => {
            // A named account's hooks live in its own home, which only its own repair fixes.
            let account = if login.is_default() {
                None
            } else {
                layout_hook_problem(login.health(&crate::agents::ambient_env()), hook_fix)
            };
            let account_failed = account.is_some();
            problems.extend(account);
            let mut push = |clearable, text| problems.push(TrustProblem { text, clearable });
            match crate::agents::preflight_hooks(
                adapter,
                &env,
                crate::agents::TurnLifecycleNeed::Required,
            ) {
                Ok(()) => {}
                Err(HookPreflightErr::TurnLifecycleUnsupported { reason }) => push(
                    false,
                    format!(
                        "{kind} cannot be supervised: a verified executable turn-lifecycle \
                         signal is required; {reason}"
                    ),
                ),
                Err(_) if account_failed => {}
                Err(HookPreflightErr::HooksMissing) => push(
                    true,
                    format!(
                        "{kind} hooks are missing, so the supervised turn cannot report \
                         completion; run `rimz hooks install {kind}`"
                    ),
                ),
                Err(HookPreflightErr::HooksUntrusted { hooks, fix }) => push(
                    true,
                    format!("{kind} hooks are installed but not trusted ({hooks}); {fix}"),
                ),
                Err(HookPreflightErr::HooksDisabled { reason, fix }) => {
                    push(
                        true,
                        format!("{kind} cannot be supervised: {reason}; {fix}"),
                    );
                }
            }
            if let Some((cwd, repo_root)) = folder {
                match preflight_supervised_dir(adapter, login, &env, cwd, repo_root) {
                    Ok(()) => {}
                    Err(error @ LaunchDirRefusal::Home { .. }) => {
                        push(false, format!("{error}; {WORKFLOW_HOME_FIX}"));
                    }
                    Err(error) => push(true, error.to_string()),
                }
            }
        }
        TrustRecipe::Layout => {
            problems.extend(layout_hook_problem(
                login.health(&crate::agents::ambient_env()),
                hook_fix,
            ));
            let mut push = |clearable, text| problems.push(TrustProblem { text, clearable });
            if let Some((cwd, hint)) = folder
                && let Some(FolderTrust::Restricted { key }) = adapter.folder_trust(cwd, hint, &env)
            {
                push(
                    true,
                    format!(
                        "{kind} folder `{}` is saved untrusted; it will stop at its Folder \
                         access prompt on every launch; {}; RimZ leaves the saved decision alone",
                        key.display(),
                        FolderTrust::RESTRICTED_FIX
                    ),
                );
            }
        }
    }
    problems
}

/// The layout recipe's hook verdict for a workflow cell, from its account's health: a hook
/// problem keeps its own fix and the user clears it; any other account problem ends the attempt.
fn layout_hook_problem(
    health: Result<(), crate::agents::BirthLoginErr>,
    hook_fix: impl FnOnce() -> String,
) -> Option<TrustProblem> {
    use crate::agents::BirthLoginErr;
    let (clearable, text) = match health.err()? {
        BirthLoginErr::HooksUntrusted {
            kind,
            name,
            choice: Some(choice),
            ..
        } => (
            true,
            format!(
                "{kind} account `{name}` has untrusted RimZ hooks, and only the user can trust \
                 them: run `{}` once and {choice}",
                hook_fix()
            ),
        ),
        error @ (BirthLoginErr::HooksMissing { .. }
        | BirthLoginErr::HooksDisabled { .. }
        | BirthLoginErr::HooksUntrusted { .. }) => (true, error.to_string()),
        error => (false, error.to_string()),
    };
    Some(TrustProblem { text, clearable })
}

/// How a workflow moves its agents off the home directory.
pub(super) const WORKFLOW_HOME_FIX: &str = "start the workflow from a project directory";

#[cfg(test)]
mod tests {

    fn untrusted_hooks(choice: Option<&'static str>) -> crate::agents::BirthLoginErr {
        crate::agents::BirthLoginErr::HooksUntrusted {
            kind: crate::ids::AgentKind::new_unchecked("codex"),
            name: "team-1".parse().unwrap(),
            home: Box::new("/private/codex-home".into()),
            env_key: Some("CODEX_HOME"),
            hooks: "SessionStart, UserPromptSubmit".into(),
            fix: "run /hooks inside codex and trust the RimZ hooks".into(),
            choice,
        }
    }

    #[test]
    fn hook_trust_verdict_depends_on_the_command() {
        for (kind, provider, choice) in [
            ("hermes", "Hermes", "answer y to each RimZ hook prompt"),
            ("codex", "Codex", "choose \"Trust all and continue\""),
        ] {
            for unattended in [
                None,
                Some(super::Unattended::Team),
                Some(super::Unattended::Subagent),
                Some(super::Unattended::Agent),
            ] {
                let mut error = untrusted_hooks(Some(choice));
                if let crate::agents::BirthLoginErr::HooksUntrusted {
                    kind: agent_kind, ..
                } = &mut error
                {
                    *agent_kind = crate::ids::AgentKind::new_unchecked(kind);
                }
                let result = super::preflight_hooks(
                    Err(error),
                    || unattended,
                    || {
                        assert!(unattended.is_some(), "watched launches need no fix lookup");
                        "rimz agents sol".into()
                    },
                    &mut Default::default(),
                );
                if let Some(context) = unattended {
                    let text = result
                        .expect_err("an unwatched trust prompt must refuse")
                        .to_string();
                    for expected in [
                        context.to_string().as_str(),
                        "only the user can trust them",
                        "ask the user to run `rimz agents sol` once",
                        choice,
                    ] {
                        assert!(text.contains(expected), "{text}");
                    }
                    for excluded in [
                        "/private/codex-home",
                        "SessionStart",
                        "UserPromptSubmit",
                        "CODEX_HOME",
                    ] {
                        assert!(!text.contains(excluded), "{text}");
                    }
                } else {
                    assert!(result.is_ok(), "{result:?}");
                    assert_eq!(
                        result.unwrap().unwrap().to_string(),
                        format!(
                            "rimz: {kind} account `team-1` has untrusted RimZ hooks. {provider} will ask you to trust them in the new pane: {choice}, or RimZ cannot track this agent."
                        )
                    );
                }
            }
        }
    }

    #[test]
    fn hook_notice_is_once_per_account_per_command() {
        let mut notices = Vec::new();
        let mut noticed = Default::default();
        for name in ["team-1", "team-1", "team-2"] {
            let mut error = untrusted_hooks(Some("choose \"Trust all and continue\""));
            if let crate::agents::BirthLoginErr::HooksUntrusted { name: account, .. } = &mut error {
                *account = name.parse().unwrap();
            }
            let notice = super::preflight_hooks(
                Err(error),
                || None,
                || panic!("watched launches need no fix lookup"),
                &mut noticed,
            )
            .unwrap();
            notices.extend(notice);
        }
        let text = notices
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(text.contains("`team-1`"));
        assert!(text.contains("`team-2`"));
    }

    #[test]
    fn hook_trust_without_a_pane_choice_and_other_errors_pass_through() {
        super::preflight_hooks(
            Ok(()),
            || panic!("healthy launches need no caller lookup"),
            || panic!("healthy launches need no fix lookup"),
            &mut Default::default(),
        )
        .unwrap();
        for unattended in [None, Some(super::Unattended::Agent)] {
            let error = untrusted_hooks(None);
            let expected = error.to_string();
            let result = super::preflight_hooks(
                Err(error),
                || unattended,
                || panic!("non-opted-in providers keep their original error"),
                &mut Default::default(),
            );
            assert_eq!(result.unwrap_err().to_string(), expected);
        }
        let error = crate::agents::BirthLoginErr::MissingHome {
            kind: crate::ids::AgentKind::new_unchecked("codex"),
            name: crate::ids::LoginName::default_login(),
            home: "/missing".into(),
        };
        let expected = error.to_string();
        assert_eq!(
            super::preflight_hooks(
                Err(error),
                || panic!("other health errors need no caller lookup"),
                || panic!("other health errors need no fix lookup"),
                &mut Default::default(),
            )
            .unwrap_err()
            .to_string(),
            expected
        );
    }

    #[test]
    fn every_workflow_hook_refusal_keeps_its_fix_and_is_cleared_in_place() {
        use crate::agents::BirthLoginErr;
        let kind = crate::ids::AgentKind::new_unchecked("codex");
        let name = crate::ids::LoginName::default_login();
        for error in [
            BirthLoginErr::HooksMissing {
                kind: kind.clone(),
                name: name.clone(),
                home: "/codex".into(),
            },
            BirthLoginErr::HooksDisabled {
                kind,
                name,
                reason: "hooks disabled".into(),
                fix: "enable hooks".into(),
            },
            untrusted_hooks(None),
        ] {
            let expected = super::TrustProblem {
                text: error.to_string(),
                clearable: true,
            };
            let problem = super::layout_hook_problem(Err(error), || {
                panic!("the original error carries its fix")
            });
            assert_eq!(problem, Some(expected));
        }
        let problem = super::layout_hook_problem(
            Err(untrusted_hooks(Some("choose \"Trust all and continue\""))),
            || "rimz hooks trust codex".into(),
        )
        .unwrap();
        assert!(problem.clearable);
        assert_eq!(
            problem.text,
            "codex account `team-1` has untrusted RimZ hooks, and only the user can trust them: \
             run `rimz hooks trust codex` once and choose \"Trust all and continue\""
        );
        assert_eq!(super::layout_hook_problem(Ok(()), String::new), None);
    }

    #[test]
    fn restricted_launch_verdict_depends_on_the_command() {
        for unattended in [
            None,
            Some(super::Unattended::Team),
            Some(super::Unattended::Subagent),
            Some(super::Unattended::Agent),
        ] {
            let result = super::preflight(
                "codex",
                std::path::Path::new("/repo"),
                Some(crate::agents::FolderTrust::Restricted {
                    key: "/repo".into(),
                }),
                unattended,
            );
            assert_eq!(result.is_err(), unattended.is_some());
            if let Err(error) = result {
                let text = error.to_string();
                assert!(text.contains(&unattended.unwrap().to_string()));
                assert!(text.contains("saved untrusted"));
                if matches!(unattended, Some(super::Unattended::Agent)) {
                    assert!(text.contains("ask the user to trust the folder in Codex"));
                    assert!(!text.contains("in the pane"));
                } else {
                    assert!(text.contains("Open restricted"));
                }
                assert!(!text.contains("rimz trust grant"));
            }
        }
    }

    #[test]
    fn empty_dir_undecided_fix_is_machine_wide() {
        if std::env::var_os("RIMZ_TEST_TRUST_LINKED_HOME").is_none() {
            let dir = tempfile::tempdir().unwrap();
            let real = dir.path().join("real");
            let link = dir.path().join("link");
            std::fs::create_dir_all(real.join("empty/child")).unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "launcher::trust::tests::empty_dir_undecided_fix_is_machine_wide",
                    "--nocapture",
                ])
                .env("RIMZ_UNIT_TEST_RIMZ_HOME", &link)
                .env("RIMZ_TEST_TRUST_LINKED_HOME", "1")
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let cwd = crate::disk::paths::empty_dir_root().join("child");
        let resolved = cwd.canonicalize().unwrap();
        for cwd in [&cwd, &resolved] {
            for unattended in [
                None,
                Some(super::Unattended::Subagent),
                Some(super::Unattended::Agent),
            ] {
                let gap = crate::agents::FolderTrustGap {
                    key: cwd.to_path_buf(),
                    path: "/config".into(),
                    grant: Ok(crate::agents::FolderTrustPreview::new(None, String::new())),
                };
                let result = super::preflight(
                    "claude",
                    cwd,
                    Some(crate::agents::FolderTrust::Undecided(gap)),
                    unattended,
                );
                assert_eq!(result.is_err(), unattended.is_some());
                let text = match result {
                    Ok(notice) => notice.unwrap().to_string(),
                    Err(error) => error.to_string(),
                };
                assert!(
                    text.contains("run `rimz trust grant --empty-dir`"),
                    "{text}"
                );
                assert!(!text.contains("--harness"), "{text}");
                assert!(!text.contains(" in `"), "{text}");
            }
        }
    }

    #[test]
    fn agent_undecided_refusal_names_the_key_and_both_relaunch_exits() {
        let gap = crate::agents::FolderTrustGap {
            key: "/target".into(),
            path: "/config".into(),
            grant: Ok(crate::agents::FolderTrustPreview::new(None, String::new())),
        };
        let error = super::preflight(
            "claude",
            std::path::Path::new("/target"),
            Some(crate::agents::FolderTrust::Undecided(gap)),
            Some(super::Unattended::Agent),
        )
        .expect_err("agent caller must not leave an unwatched prompt");
        let text = error.to_string();
        for expected in [
            "claude",
            "/target",
            "nobody watching",
            "ask the user to run `rimz trust grant --harness claude`",
            "--cwd <DIR>",
            "dropping `--cwd` uses your own checkout",
        ] {
            assert!(text.contains(expected), "{text}");
        }
    }

    #[test]
    fn agent_restricted_refusal_leaves_the_saved_decision_alone() {
        let error = super::preflight(
            "codex",
            std::path::Path::new("/target"),
            Some(crate::agents::FolderTrust::Restricted {
                key: "/target".into(),
            }),
            Some(super::Unattended::Agent),
        )
        .unwrap_err();
        let text = error.to_string();
        for expected in [
            "/target",
            "ask the user to trust the folder in Codex",
            "--cwd <DIR>",
            "RimZ leaves the saved decision alone",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!text.contains("rimz trust grant"));
        assert!(!text.contains("in the pane"));
    }

    #[test]
    fn agent_grok_subfolder_under_git_tracked_home_refusal_is_grammatical() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        std::fs::create_dir(home.join(".git")).unwrap();
        std::fs::write(home.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let sub = home.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let env = std::collections::BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            ("GROK_HOME".into(), home.join(".grok").display().to_string()),
        ]);
        let grok = crate::agents::definition_by_kind("grok").unwrap();
        let trust = grok.folder_trust(&sub, Some(&home), &env);
        let error = super::preflight("grok", &sub, trust, Some(super::Unattended::Agent))
            .expect_err("agent-started grok launch in undecided home subfolder must refuse");
        assert_eq!(
            error.to_string(),
            format!(
                "agent-started launch refused: grok has no trust decision for `{home}`; \
                 the pane would stop at its folder-trust prompt with nobody watching; \
                 ask the user to answer grok's folder-trust prompt once in `{sub}`, or disable \
                 grok's folder trust for this account (a grant run in `{home}` itself does nothing \
                 because grok always trusts it); {}",
                super::AGENT_RELAUNCH,
                home = home.display(),
                sub = sub.display(),
            )
        );
    }

    #[test]
    fn non_room_account_pins_mismatch_and_load_errors() {
        let codex = crate::ids::AgentKind::new_unchecked("codex");
        let default_login = crate::agents::ProviderLogin::default_for(codex.clone());
        let work_name: crate::ids::LoginName = "work".parse().unwrap();
        let other_name: crate::ids::LoginName = "other".parse().unwrap();
        let work_login = crate::agents::ProviderLogin::named(
            codex.clone(),
            work_name.clone(),
            "/accounts/work".into(),
        )
        .unwrap();
        let other_login = crate::agents::ProviderLogin::named(
            codex.clone(),
            other_name.clone(),
            "/accounts/other".into(),
        )
        .unwrap();

        let default_room = crate::agents::RoomAccounts::default();
        assert_eq!(
            super::non_room_account_in(Some(&default_room), &default_login),
            None
        );
        assert_eq!(
            super::non_room_account_in(Some(&default_room), &work_login),
            Some(&work_name)
        );

        let work_room = crate::agents::RoomAccounts::from(crate::ids::RoomLogins::from([(
            codex,
            work_name.clone(),
        )]));
        assert_eq!(
            super::non_room_account_in(Some(&work_room), &work_login),
            None
        );
        assert_eq!(
            super::non_room_account_in(Some(&work_room), &default_login),
            Some(default_login.name())
        );
        assert_eq!(
            super::non_room_account_in(Some(&work_room), &other_login),
            Some(&other_name)
        );

        let unavailable = crate::agents::RoomAccounts::unavailable(
            crate::agents::RoomLoginErr::Blocked(crate::trust::HeldItemRefusal::direct(
                crate::trust::ItemId::new(crate::trust::ItemKind::Account, "codex"),
                crate::trust::ItemState::New,
                None,
                None,
            )),
        );
        assert_eq!(
            super::non_room_account_in(Some(&unavailable), &default_login),
            Some(default_login.name())
        );
        assert_eq!(
            super::non_room_account_in(None, &default_login),
            Some(default_login.name())
        );
        assert_eq!(
            super::non_room_account_in(None, &work_login),
            Some(&work_name)
        );

        let dir = tempfile::tempdir().unwrap();
        let missing_record = dir.path().join("workspace.json");
        let machine = crate::config::MachineConfig::default();
        assert_eq!(
            super::non_room_account(&missing_record, dir.path(), &machine, &default_login),
            None
        );
        assert_eq!(
            super::non_room_account(&missing_record, dir.path(), &machine, &work_login),
            Some(&work_name)
        );

        let corrupt_record = dir.path().join("corrupt.json");
        std::fs::write(&corrupt_record, b"{not valid json").unwrap();
        assert_eq!(
            super::non_room_account(&corrupt_record, dir.path(), &machine, &default_login),
            Some(default_login.name())
        );
        assert_eq!(
            super::non_room_account(&corrupt_record, dir.path(), &machine, &work_login),
            Some(&work_name)
        );
    }
}
