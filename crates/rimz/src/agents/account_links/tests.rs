use super::*;
use std::fs;
use std::os::unix::fs::symlink;
use std::sync::Arc;

fn names(path: &Path) -> Vec<String> {
    top_level(path).unwrap().into_iter().collect()
}

struct Fixture {
    temp: Arc<tempfile::TempDir>,
    user: PathBuf,
    named: PathBuf,
    native: PathBuf,
    lock: PathBuf,
    account: LoginKey,
}

impl Fixture {
    fn new(kind: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let named = temp.path().join("named");
        fs::create_dir(&named).unwrap();
        Self {
            named,
            native: temp.path().join("native"),
            lock: temp.path().join("account.lock"),
            account: format!("{kind}@work").parse().unwrap(),
            user: temp.path().to_path_buf(),
            temp: Arc::new(temp),
        }
    }

    fn sibling(&self, name: &str) -> Self {
        let named = self.user.join(name);
        fs::create_dir(&named).unwrap();
        Self {
            named,
            native: self.native.clone(),
            lock: self.lock.clone(),
            account: LoginKey::new(self.account.kind.clone(), name.parse().unwrap()),
            user: self.user.clone(),
            temp: Arc::clone(&self.temp),
        }
    }

    fn stowed() -> Self {
        let mut home = Self::new("codex");
        fs::create_dir_all(home.user.join("dotfiles/.rimz/accounts/codex/work")).unwrap();
        symlink("dotfiles/.rimz", home.user.join(".rimz")).unwrap();
        home.named = home.user.join(".rimz/accounts/codex/work");
        home.native = home.user.join(".codex");
        home
    }

    fn run_with(&self, shared: bool, agents: Option<usize>) -> Result<ShareReport, ShareErr> {
        self.run_under(shared, agents, DaemonSessions::Clear)
    }

    fn run_under(
        &self,
        shared: bool,
        agents: Option<usize>,
        daemon: DaemonSessions,
    ) -> Result<ShareReport, ShareErr> {
        reconcile_homes(
            &Homes {
                adapter: super::super::definition_by_kind(self.account.kind.as_str()).unwrap(),
                account: &self.account,
                named: &self.named,
                default: &self.native,
                user: Some(&self.user),
                shared,
                lock: &self.lock,
                daemon_writes: &|| daemon,
            },
            &|| agents,
        )
    }

    fn run(&self, shared: bool) -> ShareReport {
        self.run_with(shared, Some(0)).unwrap()
    }

    fn aside(&self) -> PathBuf {
        let root = self.named.join(ASIDE_DIR);
        let [stamp] = &names(&root)[..] else {
            panic!("expected one set-aside directory, found {:?}", names(&root));
        };
        root.join(stamp)
    }
}

#[test]
fn launch_reports_keep_declared_and_history_moves_but_record_upkeep() {
    let home = Fixture::new("claude");
    for root in [&home.named, &home.native] {
        fs::create_dir_all(root.join("projects")).unwrap();
        fs::write(root.join("settings.json"), "{}").unwrap();
        fs::write(root.join("history.jsonl"), "history").unwrap();
    }
    for name in ["policy-limits.json", "settings.json.tmp.123"] {
        symlink(home.native.join(name), home.named.join(name)).unwrap();
    }
    let mut report = home.run(true);
    report.left_local.push(home.named.join("unmovable"));
    let all = report.warnings();
    assert_eq!(all.len(), 6);
    let launch = report.launch_warnings();
    assert_eq!(launch.len(), 3, "{launch:?}");
    for name in ["settings.json", "projects", "unmovable"] {
        assert!(
            launch
                .iter()
                .any(|line| line.contains(&format!("/{name} ")))
        );
    }
    for line in &all {
        assert!(report.to_string().contains(line));
    }
    let quiet = report.maintenance().expect("upkeep needs a record");
    assert_eq!(quiet.login, home.account);
    assert_eq!(quiet.account_home, home.named);
    assert_eq!(
        quiet.removed,
        ["policy-limits.json", "settings.json.tmp.123"]
    );
    assert_eq!(quiet.aside_dir, Some(home.aside()));
    assert_eq!(quiet.set_aside, ["history.jsonl"]);
    assert!(quiet.repeated.is_empty());
    let clean = home.run(true);
    assert!(clean.launch_warnings().is_empty());
    assert!(clean.maintenance().is_none());
    symlink(
        home.native.join("policy-limits.json"),
        home.named.join("policy-limits.json"),
    )
    .unwrap();
    let removed = home.run(true);
    assert!(removed.launch_warnings().is_empty());
    let quiet = removed.maintenance().unwrap();
    assert_eq!(quiet.removed, ["policy-limits.json"]);
    assert!(quiet.aside_dir.is_none());
    assert!(quiet.set_aside.is_empty() && quiet.repeated.is_empty());
}

#[test]
fn quiet_set_asides_repeat_by_account_and_name() {
    let home = Fixture::new("claude");
    for root in [&home.named, &home.native] {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join("settings.json"), "{}").unwrap();
        fs::write(root.join("history.jsonl"), "first").unwrap();
    }
    let first = home.run(true);
    assert!(
        first.maintenance().is_some(),
        "first quiet move needs a record"
    );
    assert!(first.maintenance().unwrap().repeated.is_empty());
    for name in ["settings.json", "history.jsonl"] {
        fs::remove_file(home.named.join(name)).unwrap();
        fs::write(home.named.join(name), "{}").unwrap();
    }
    fs::write(home.native.join("other-state"), "shared").unwrap();
    fs::write(home.named.join("other-state"), "local").unwrap();
    let second = home.run(true);
    assert_eq!(second.launch_warnings().len(), 1);
    let quiet = second.maintenance().unwrap();
    assert_eq!(quiet.set_aside, ["history.jsonl", "other-state"]);
    assert_eq!(quiet.repeated, ["history.jsonl"]);
    let sibling = home.sibling("personal");
    fs::write(sibling.named.join("history.jsonl"), "separate").unwrap();
    assert!(sibling.run(true).maintenance().unwrap().repeated.is_empty());
}

#[test]
fn earlier_asides_count_even_when_the_preserved_link_is_dangling() {
    let home = Fixture::new("claude");
    let earlier = home.named.join(ASIDE_DIR).join("earlier");
    fs::create_dir_all(&earlier).unwrap();
    symlink("/missing/provider-state", earlier.join("history.jsonl")).unwrap();
    fs::create_dir_all(&home.native).unwrap();
    fs::write(home.native.join("history.jsonl"), "shared").unwrap();
    fs::write(home.named.join("history.jsonl"), "local").unwrap();
    let report = home.run(true);
    assert!(report.maintenance().is_some(), "quiet move needs a record");
    assert_eq!(report.maintenance().unwrap().repeated, ["history.jsonl"]);
}

#[test]
fn a_fresh_shared_account_links_every_entry_that_is_not_private() {
    let home = Fixture::new("codex");
    fs::create_dir_all(home.native.join("sessions")).unwrap();
    fs::create_dir_all(home.native.join("packages")).unwrap();
    for file in ["history.jsonl", "auth.json", "config.toml", "AGENTS.md"] {
        fs::write(home.native.join(file), file).unwrap();
    }
    let report = home.run(true);
    assert_eq!(
        report.linked,
        [
            "config.toml",
            "AGENTS.md",
            "rules",
            "archived_sessions",
            "history.jsonl",
            "sessions"
        ]
    );
    assert!(report.warnings().is_empty());
    assert_eq!(
        names(&home.named),
        report
            .linked
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    );
    for name in &report.linked {
        assert_eq!(
            fs::read_link(home.named.join(name)).unwrap(),
            Path::new("../native").join(name)
        );
        assert_eq!(
            home.named.join(name).canonicalize().unwrap(),
            home.native.join(name).canonicalize().unwrap()
        );
    }
    fs::write(home.named.join("sessions/rollout.jsonl"), "turn").unwrap();
    assert_eq!(
        fs::read_to_string(home.native.join("sessions/rollout.jsonl")).unwrap(),
        "turn"
    );

    let before = names(&home.named);
    let again = home.run(true);
    assert!(again.linked.is_empty());
    assert_eq!(again.current, report.linked);
    assert!(again.moved.is_empty() && again.unlinked.is_empty());
    assert_eq!(names(&home.named), before);
    assert_eq!(again.to_string(), "");
}

#[test]
fn an_entry_only_the_account_has_moves_to_the_default_home() {
    let home = Fixture::new("claude");
    fs::create_dir_all(home.named.join("projects/repo")).unwrap();
    fs::write(home.named.join("projects/repo/session.jsonl"), "mine").unwrap();
    fs::write(home.named.join("history.jsonl"), "typed").unwrap();
    let report = home.run(true);
    assert_eq!(report.moved, ["history.jsonl", "projects"]);
    assert!(report.warnings().is_empty());
    for name in ["history.jsonl", "projects"] {
        assert_eq!(
            fs::read_link(home.named.join(name)).unwrap(),
            Path::new("../native").join(name)
        );
        assert!(
            !fs::symlink_metadata(home.native.join(name))
                .unwrap()
                .is_symlink()
        );
    }
    assert_eq!(
        fs::read_to_string(home.native.join("projects/repo/session.jsonl")).unwrap(),
        "mine"
    );
    assert!(!home.named.join(ASIDE_DIR).exists());
}

#[test]
fn a_conflict_is_set_aside_and_a_second_one_lands_beside_the_first() {
    let home = Fixture::new("claude");
    fs::create_dir(&home.native).unwrap();
    fs::write(home.native.join("history.jsonl"), "default").unwrap();
    fs::write(home.named.join("history.jsonl"), "first").unwrap();
    symlink("elsewhere", home.named.join("plugins")).unwrap();
    let report = home.run(true);
    let aside = home.aside();
    assert_eq!(
        report.set_aside,
        [
            (home.named.join("plugins"), aside.join("plugins")),
            (
                home.named.join("history.jsonl"),
                aside.join("history.jsonl")
            ),
        ]
    );
    assert_eq!(report.warnings().len(), 2);
    for warning in report.warnings() {
        assert!(report.to_string().contains(&warning), "{report}");
    }
    assert!(
        report.warnings()[1].contains(&aside.join("history.jsonl").display().to_string()),
        "{:?}",
        report.warnings()
    );
    assert_eq!(
        fs::read_to_string(aside.join("history.jsonl")).unwrap(),
        "first"
    );
    assert_eq!(
        fs::read_link(aside.join("plugins")).unwrap(),
        home.named.canonicalize().unwrap().join("elsewhere")
    );
    assert_eq!(
        fs::read_to_string(home.named.join("history.jsonl")).unwrap(),
        "default"
    );
    assert_eq!(
        fs::read_to_string(home.native.join("history.jsonl")).unwrap(),
        "default"
    );

    fs::remove_file(home.named.join("history.jsonl")).unwrap();
    fs::write(home.named.join("history.jsonl"), "second").unwrap();
    let again = home.run(true);
    let [(_, second)] = &again.set_aside[..] else {
        panic!("expected one set-aside entry, got {:?}", again.set_aside);
    };
    assert_ne!(second.parent(), Some(aside.as_path()));
    assert_eq!(fs::read_to_string(second).unwrap(), "second");
    assert_eq!(
        fs::read_to_string(aside.join("history.jsonl")).unwrap(),
        "first"
    );
}

#[test]
fn private_names_and_their_dotted_siblings_stay_real() {
    for (kind, private) in [
        (
            "codex",
            &[
                "auth.json",
                "auth.json.bak",
                "app-server-control",
                "packages",
                "models_cache.json",
                "models_cache.json.bak",
                "mention_usage.json",
            ][..],
        ),
        (
            "claude",
            &[
                ".credentials.json",
                ".claude.json",
                ".claude.json.backup",
                ".oauth_refresh.lock",
                ".last-update-result.json",
                "policy-limits.json",
                "policy-limits.json.stamp.json",
                "remote-settings.json",
                "remote-settings.json.synced-at",
                "mcp-needs-auth-cache.json",
                "rm-guard",
            ][..],
        ),
        (
            "grok",
            &[
                "auth.json",
                "auth.json.bak",
                "mcp_credentials.json",
                "agent-host",
                "daemon",
                "sessions",
                "leader.sock",
                "active_sessions.json",
                "active_sessions.json.corrupt",
                "managed_config.toml",
                "requirements.toml",
                "worktrees.db",
                "worktrees.db-shm",
                "worktrees.db-wal",
            ][..],
        ),
    ] {
        let home = Fixture::new(kind);
        fs::create_dir(&home.native).unwrap();
        fs::create_dir_all(home.named.join(ASIDE_DIR).join("old")).unwrap();
        for name in private {
            fs::write(home.native.join(name), "default").unwrap();
            fs::write(home.named.join(name), "account").unwrap();
        }
        fs::write(home.native.join("auth.jsonl"), "not private").unwrap();
        let report = home.run(true);
        assert!(report.set_aside.is_empty(), "{kind}");
        assert!(report.linked.contains(&"auth.jsonl".to_owned()), "{kind}");
        for name in private {
            assert!(!report.linked.iter().any(|linked| linked == name), "{kind}");
            assert_eq!(
                fs::read_to_string(home.named.join(name)).unwrap(),
                "account"
            );
            assert_eq!(
                fs::read_to_string(home.native.join(name)).unwrap(),
                "default"
            );
        }
        assert_eq!(names(&home.named.join(ASIDE_DIR)), ["old"]);
        assert!(!home.native.join(ASIDE_DIR).exists());
    }
}

#[test]
fn switching_to_standalone_unlinks_history_and_keeps_settings() {
    let home = Fixture::new("codex");
    fs::create_dir_all(home.native.join("sessions")).unwrap();
    fs::write(home.native.join("history.jsonl"), "typed").unwrap();
    fs::write(home.named.join("auth.json"), "token").unwrap();
    symlink("/elsewhere/notes", home.named.join("notes")).unwrap();
    home.run(true);
    fs::remove_file(home.named.join("notes")).unwrap();
    symlink("/elsewhere/notes", home.named.join("notes")).unwrap();

    let report = home.run(false);
    assert_eq!(
        report.unlinked,
        ["archived_sessions", "history.jsonl", "sessions"]
    );
    assert_eq!(report.current, ["config.toml", "AGENTS.md", "rules"]);
    assert_eq!(
        names(&home.named),
        [
            ASIDE_DIR,
            "AGENTS.md",
            "auth.json",
            "config.toml",
            "notes",
            "rules"
        ]
    );
    assert!(home.native.join("sessions").is_dir());
    assert_eq!(
        fs::read_to_string(home.native.join("history.jsonl")).unwrap(),
        "typed"
    );
    assert_eq!(
        report.to_string(),
        format!(
            "unlinked from {home}: archived_sessions, history.jsonl, sessions\n",
            home = home.native.display()
        )
    );
}

#[test]
fn concurrent_reconciles_leave_one_consistent_home() {
    let home = Fixture::new("claude");
    fs::create_dir_all(home.native.join("projects")).unwrap();
    fs::write(home.native.join("history.jsonl"), "default").unwrap();
    fs::write(home.named.join("history.jsonl"), "account").unwrap();
    let reports: Vec<ShareReport> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..4).map(|_| scope.spawn(|| home.run(true))).collect();
        runs.into_iter().map(|run| run.join().unwrap()).collect()
    });
    let set_aside: Vec<_> = reports
        .iter()
        .flat_map(|report| &report.set_aside)
        .collect();
    assert_eq!(set_aside.len(), 1, "{set_aside:?}");
    assert_eq!(
        reports
            .iter()
            .filter(|report| report.linked.iter().any(|name| name == "projects"))
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(home.aside().join("history.jsonl")).unwrap(),
        "account"
    );
    for name in ["history.jsonl", "projects"] {
        assert_eq!(
            fs::read_link(home.named.join(name)).unwrap(),
            Path::new("../native").join(name)
        );
    }
}

#[test]
fn a_directory_conflict_under_live_agents_refuses_before_any_change() {
    let home = Fixture::new("claude");
    fs::create_dir_all(home.native.join("projects")).unwrap();
    fs::create_dir_all(home.named.join("projects")).unwrap();
    fs::write(home.named.join("projects/session.jsonl"), "live").unwrap();
    fs::write(home.native.join("history.jsonl"), "default").unwrap();
    let before = names(&home.named);
    for agents in [Some(2), None] {
        let error = home.run_with(true, agents).unwrap_err();
        assert!(
            matches!(&error, ShareErr::LiveAgents { entry, .. } if entry == "projects"),
            "{error}"
        );
        let text = error.to_string();
        assert!(text.contains("claude@work"), "{text}");
        assert!(text.contains("`projects`"), "{text}");
        assert!(
            text.contains("set `history = \"standalone\"` under `[accounts.claude.work]`"),
            "{text}"
        );
        assert_eq!(text.contains("2 live agent(s)"), agents.is_some(), "{text}");
        assert_eq!(names(&home.named), before);
    }

    let report = home.run_with(true, Some(0)).unwrap();
    assert_eq!(
        report.set_aside,
        [(home.named.join("projects"), home.aside().join("projects"))]
    );
    assert_eq!(
        fs::read_to_string(home.aside().join("projects/session.jsonl")).unwrap(),
        "live"
    );
}

#[test]
fn a_file_conflict_never_asks_about_live_agents() {
    let home = Fixture::new("claude");
    fs::create_dir(&home.native).unwrap();
    fs::write(home.native.join("history.jsonl"), "default").unwrap();
    fs::write(home.named.join("history.jsonl"), "account").unwrap();
    let report = reconcile_homes(
        &Homes {
            adapter: super::super::definition_by_kind("claude").unwrap(),
            account: &home.account,
            named: &home.named,
            default: &home.native,
            user: Some(&home.user),
            shared: true,
            lock: &home.lock,
            daemon_writes: &|| panic!("a file moves aside under any daemon"),
        },
        &|| -> Option<usize> { panic!("a file moves aside under any agent") },
    )
    .unwrap();
    assert_eq!(report.set_aside.len(), 1);
}

#[test]
fn a_launch_from_a_pane_on_the_account_links_to_the_providers_own_home() {
    let temp = tempfile::tempdir().unwrap();
    let named = temp.path().join("work");
    let native = temp.path().join("home/.codex");
    fs::create_dir_all(native.join("sessions")).unwrap();
    fs::create_dir(&named).unwrap();
    let accounts: crate::config::AccountsConfig = toml::from_str(&format!(
        "[codex.work]\nhome = {:?}\n",
        named.display().to_string()
    ))
    .unwrap();
    let login = crate::agents::LoginCatalog::from_config(&accounts)
        .unwrap()
        .select(&AgentKind::new_unchecked("codex"), &"work".parse().unwrap())
        .unwrap();
    let ambient = BTreeMap::from([
        (
            "HOME".to_owned(),
            temp.path().join("home").display().to_string(),
        ),
        ("CODEX_HOME".to_owned(), named.display().to_string()),
    ]);
    let report = reconcile(&login, &ambient, &|| Some(0)).unwrap().unwrap();
    assert_eq!(report.default_home, native);
    assert_eq!(
        fs::read_link(named.join("sessions")).unwrap(),
        native.join("sessions")
    );
    assert!(
        reconcile(
            &ProviderLogin::default_for(AgentKind::new_unchecked("codex")),
            &ambient,
            &|| Some(0)
        )
        .unwrap()
        .is_none()
    );
}

#[test]
fn migration_removes_owned_skill_links_and_preserves_user_entries() {
    for user_entry in [false, true] {
        let home = Fixture::new("claude");
        let skills = home.named.join("skills");
        fs::create_dir_all(&skills).unwrap();
        symlink(
            crate::disk::paths::skills_library_under(&crate::disk::paths::agents_home())
                .join("owned"),
            skills.join("owned"),
        )
        .unwrap();
        if user_entry {
            fs::create_dir(skills.join("user")).unwrap();
        }
        fs::create_dir_all(home.native.join("skills")).unwrap();
        home.run(false);
        assert_eq!(
            fs::read_link(&skills).unwrap(),
            Path::new("../native/skills")
        );
        let expected: &[&str] = if user_entry { &["user"] } else { &[] };
        assert_eq!(names(&home.aside().join("skills")), expected);
    }
}

#[test]
fn moving_skills_to_the_native_home_removes_owned_links() {
    let home = Fixture::new("claude");
    fs::create_dir_all(home.named.join("skills/user")).unwrap();
    symlink(
        crate::disk::paths::skills_library_under(&crate::disk::paths::agents_home()).join("owned"),
        home.named.join("skills/owned"),
    )
    .unwrap();
    let report = home.run(false);
    assert_eq!(report.moved, ["skills"]);
    assert_eq!(names(&home.native.join("skills")), ["user"]);
}

#[test]
fn a_standalone_account_shares_settings_alone_and_rerun_changes_nothing() {
    for (kind, files, dirs) in [
        ("codex", &["config.toml", "AGENTS.md"][..], &["rules"][..]),
        (
            "claude",
            &["settings.json", "settings.local.json", "CLAUDE.md"][..],
            &["skills", "plugins", "agents", "commands", "output-styles"][..],
        ),
    ] {
        let home = Fixture::new(kind);
        let (named, native) = (&home.named, &home.native);
        fs::create_dir_all(native.join("sessions")).unwrap();
        fs::create_dir_all(named.join("projects")).unwrap();
        let report = home.run(false);
        assert_eq!(report.linked.len(), files.len() + dirs.len());
        assert!(report.current.is_empty());
        assert!(report.moved.is_empty());
        assert!(named.join("projects").is_dir());
        assert!(!named.join("sessions").exists());
        for name in files.iter().chain(dirs) {
            assert_eq!(
                fs::read_link(named.join(name)).unwrap(),
                Path::new("../native").join(name)
            );
            assert_eq!(native.join(name).is_dir(), dirs.contains(name));
            if files.contains(name) {
                assert!(
                    !native.join(name).exists(),
                    "missing files stay unconfigured"
                );
            }
        }
        let before = names(named);
        let again = home.run(false);
        assert!(again.linked.is_empty());
        assert_eq!(again.current, report.linked);
        assert!(again.set_aside.is_empty());
        assert!(again.notes.is_empty());
        assert_eq!(names(named), before);
        assert_eq!(again.to_string(), "");
    }
}

#[test]
fn relative_links_to_the_native_entries_are_current() {
    let home = Fixture::new("codex");
    for name in ["config.toml", "AGENTS.md", "rules"] {
        symlink(Path::new("../native").join(name), home.named.join(name)).unwrap();
    }
    let report = home.run(false);
    assert_eq!(report.current, ["config.toml", "AGENTS.md", "rules"]);
    assert!(report.linked.is_empty());
    assert_eq!(
        fs::read_link(home.named.join("config.toml")).unwrap(),
        Path::new("../native/config.toml")
    );
}

#[test]
fn relative_link_text_uses_the_ambient_home() {
    let home = Fixture::new("codex");
    let login = ProviderLogin::named(
        home.account.kind.clone(),
        home.account.name.clone(),
        home.named.clone(),
    )
    .unwrap();
    let ambient = BTreeMap::from([
        ("HOME".to_owned(), home.user.display().to_string()),
        ("CODEX_HOME".to_owned(), home.native.display().to_string()),
    ]);
    let report = reconcile(&login, &ambient, &|| Some(0)).unwrap().unwrap();
    assert!(report.warnings().is_empty());
    assert_eq!(
        fs::read_link(home.named.join("rules")).unwrap(),
        Path::new("../native/rules")
    );
    assert_eq!(
        home.named.join("rules").canonicalize().unwrap(),
        home.native.join("rules").canonicalize().unwrap()
    );
}

#[test]
fn links_stay_absolute_without_a_usable_ambient_home() {
    for user in [
        None,
        Some(String::new()),
        Some("/missing-rimz-home".to_owned()),
    ] {
        let home = Fixture::new("codex");
        let login = ProviderLogin::named(
            home.account.kind.clone(),
            home.account.name.clone(),
            home.named.clone(),
        )
        .unwrap();
        let mut ambient =
            BTreeMap::from([("CODEX_HOME".to_owned(), home.native.display().to_string())]);
        if let Some(user) = user {
            ambient.insert("HOME".to_owned(), user);
        }
        reconcile(&login, &ambient, &|| Some(0)).unwrap().unwrap();
        assert_eq!(
            fs::read_link(home.named.join("rules")).unwrap(),
            home.native.join("rules")
        );
    }
}

#[test]
fn an_account_outside_home_keeps_absolute_links() {
    let mut home = Fixture::new("codex");
    home.user = home.temp.path().join("user");
    home.native = home.user.join(".codex");
    fs::create_dir(&home.user).unwrap();
    home.run(false);
    assert_eq!(
        fs::read_link(home.named.join("rules")).unwrap(),
        home.native.join("rules")
    );
}

#[test]
fn a_provider_home_outside_home_keeps_absolute_links() {
    let mut home = Fixture::new("codex");
    home.user = home.named.clone();
    home.run(false);
    assert_eq!(
        fs::read_link(home.named.join("rules")).unwrap(),
        home.native.join("rules")
    );
}

#[test]
fn a_stowed_account_climbs_from_its_real_home_and_reruns_current() {
    let home = Fixture::stowed();
    fs::create_dir_all(home.native.join("rules")).unwrap();
    fs::write(home.native.join("rules/readme"), "shared").unwrap();
    let report = home.run(true);
    assert_eq!(
        fs::read_link(home.named.join("rules")).unwrap(),
        Path::new("../../../../../.codex/rules")
    );
    assert_eq!(
        fs::read_to_string(home.named.join("rules/readme")).unwrap(),
        "shared"
    );
    let again = home.run(true);
    assert_eq!(again.current, report.linked);
    assert_eq!(again.to_string(), "");
    assert!(!home.named.join(ASIDE_DIR).exists());
    assert_eq!(home.run(false).unlinked, ["archived_sessions", "sessions"]);
}

#[test]
fn stowed_history_links_are_found_even_through_a_symlinked_user_home() {
    for symlinked_user in [false, true] {
        let mut home = Fixture::stowed();
        if symlinked_user {
            let alias = home.user.join("alias");
            symlink(&home.user, &alias).unwrap();
            home.user = alias;
            home.named = home.user.join(".rimz/accounts/codex/work");
            home.native = home.user.join(".codex");
        }
        fs::create_dir_all(home.native.join("sessions")).unwrap();
        fs::write(home.native.join("history.jsonl"), "turn").unwrap();
        for name in ["sessions", "history.jsonl"] {
            symlink(
                Path::new("../../../../../.codex").join(name),
                home.named.join(name),
            )
            .unwrap();
        }
        let before = contents(&home.named);
        let result = home.run_with(false, Some(2));
        assert!(
            matches!(result, Err(ShareErr::LiveAgentsUnlink { .. })),
            "{result:?}"
        );
        assert_eq!(contents(&home.named), before);
        let report = home.run(false);
        assert_eq!(report.unlinked, ["history.jsonl", "sessions"]);
        assert!(fs::symlink_metadata(home.named.join("sessions")).is_err());
        assert_eq!(
            fs::read_to_string(home.native.join("history.jsonl")).unwrap(),
            "turn"
        );
    }
}

#[test]
fn stale_links_by_any_spelling_of_the_native_home_are_unlinked() {
    for symlinked_native in [false, true] {
        let mut home = Fixture::stowed();
        let real = home.user.canonicalize().unwrap();
        let mut real_native = real.join(".codex");
        if symlinked_native {
            real_native = real.join("dotfiles/codex");
            symlink("dotfiles/codex", real.join(".codex")).unwrap();
        }
        fs::create_dir_all(real_native.join("older-sessions")).unwrap();
        let alias = real.join("alias");
        symlink(&real, &alias).unwrap();
        home.named = alias.join(".rimz/accounts/codex/work");
        home.native = alias.join(".codex");
        home.user = alias;
        for (name, link) in [
            ("by-home", PathBuf::from("../../../../../.codex/./missing")),
            ("by-real-home", real.join(".codex/older-sessions")),
            ("by-real-native", real_native.join("missing")),
            ("elsewhere", real.join(".codex-other/missing")),
        ] {
            symlink(link, home.named.join(name)).unwrap();
        }
        let report = home.run(false);
        assert_eq!(
            report.unlinked,
            ["by-home", "by-real-home", "by-real-native"],
            "native home symlinked: {symlinked_native}"
        );
        assert!(
            fs::symlink_metadata(home.named.join("elsewhere"))
                .unwrap()
                .is_symlink()
        );
    }
}

#[test]
fn a_handmade_stowed_history_link_is_read_from_the_real_account_home() {
    let home = Fixture::stowed();
    fs::create_dir_all(home.native.join("older-sessions")).unwrap();
    symlink(
        "../../../../../.codex/older-sessions",
        home.named.join("sessions"),
    )
    .unwrap();
    let report = home.run(false);
    assert_eq!(report.unlinked, ["sessions"]);
    assert!(home.native.join("older-sessions").is_dir());
}

#[test]
fn a_symlinked_provider_home_stays_in_the_link_text() {
    let mut home = Fixture::new("codex");
    fs::create_dir_all(home.user.join("dotfiles/codex/rules")).unwrap();
    home.native = home.user.join(".codex");
    symlink("dotfiles/codex", &home.native).unwrap();
    home.run(false);
    assert_eq!(
        fs::read_link(home.named.join("rules")).unwrap(),
        Path::new("../.codex/rules")
    );
    assert_eq!(
        home.named.join("rules").canonicalize().unwrap(),
        home.native.join("rules").canonicalize().unwrap()
    );
}

#[test]
fn a_handmade_stowed_link_to_the_same_directory_is_replaced_under_live_writers() {
    let home = Fixture::stowed();
    fs::create_dir_all(home.native.join("sessions")).unwrap();
    symlink(
        "../../../../../.codex/./sessions",
        home.named.join("sessions"),
    )
    .unwrap();
    let result = home.run_under(true, Some(2), live(1));
    assert!(
        result.is_ok(),
        "a same-target rewrite cannot move a writer's directory: {result:?}"
    );
    let report = result.unwrap();
    assert!(report.linked.contains(&"sessions".to_owned()), "{report}");
    assert_eq!(
        fs::read_link(home.named.join("sessions")).unwrap(),
        Path::new("../../../../../.codex/sessions")
    );
    assert!(report.warnings().is_empty(), "{report}");
    assert!(!home.named.join(ASIDE_DIR).exists());
}

#[test]
fn same_target_links_are_replaced_without_consulting_live_writers() {
    for agents in [Some(2), None, Some(0)] {
        let home = Fixture::new("codex");
        fs::create_dir_all(home.native.join("sessions")).unwrap();
        fs::write(home.native.join("config.toml"), "shared").unwrap();
        for name in ["sessions", "config.toml"] {
            symlink(home.native.join(name), home.named.join(name)).unwrap();
        }
        let report = home.run_under(true, agents, live(2)).unwrap();
        for name in ["sessions", "config.toml"] {
            assert!(report.linked.contains(&name.to_owned()), "{report}");
            assert_eq!(
                fs::read_link(home.named.join(name)).unwrap(),
                Path::new("../native").join(name)
            );
            fs::remove_file(home.named.join(name)).unwrap();
            symlink(format!("../native/./{name}"), home.named.join(name)).unwrap();
        }
        assert!(report.warnings().is_empty(), "{report}");
        let report = run_unguarded(&home, true);
        for name in ["sessions", "config.toml"] {
            assert!(report.linked.contains(&name.to_owned()), "{report}");
            assert_eq!(
                fs::read_link(home.named.join(name)).unwrap(),
                Path::new("../native").join(name)
            );
        }
        assert!(report.warnings().is_empty(), "{report}");
        assert!(!home.named.join(ASIDE_DIR).exists());
        assert_eq!(
            fs::read_to_string(home.named.join("config.toml")).unwrap(),
            "shared"
        );
    }
}

#[test]
fn links_to_another_hardlink_of_the_target_are_replaced_in_place() {
    let home = Fixture::new("codex");
    fs::create_dir(&home.native).unwrap();
    fs::write(home.native.join("config.toml"), "shared").unwrap();
    let alias = home.user.join("alias.toml");
    fs::hard_link(home.native.join("config.toml"), &alias).unwrap();
    symlink(&alias, home.named.join("config.toml")).unwrap();
    let report = run_unguarded(&home, false);
    assert!(report.set_aside.is_empty(), "{report}");
    assert!(report.linked.contains(&"config.toml".to_owned()));
    assert_eq!(
        fs::read_link(home.named.join("config.toml")).unwrap(),
        Path::new("../native/config.toml")
    );
    assert_eq!(fs::read_to_string(alias).unwrap(), "shared");
    assert!(!home.named.join(ASIDE_DIR).exists());
}

#[test]
fn dangling_links_with_other_text_are_set_aside_and_relinked() {
    let home = Fixture::new("codex");
    let slot = home.named.join("config.toml");
    symlink(home.native.join("config.toml"), &slot).unwrap();
    let report = run_unguarded(&home, false);
    assert_eq!(report.set_aside.len(), 1, "{report}");
    let aside = home.aside().join("config.toml");
    assert_eq!(report.set_aside, [(slot.clone(), aside.clone())]);
    assert_eq!(
        fs::read_link(&slot).unwrap(),
        Path::new("../native/config.toml")
    );
    assert_eq!(
        fs::read_link(&aside).unwrap(),
        home.native.join("config.toml")
    );
    assert_eq!(
        report.warnings(),
        [format!(
            "codex@work account: moved {} aside to {}; the account now reads the copy in {}",
            slot.display(),
            aside.display(),
            home.native.display()
        )]
    );
}

#[test]
fn a_relative_link_set_aside_from_a_stowed_home_keeps_its_target() {
    let home = Fixture::stowed();
    fs::write(home.user.join("elsewhere"), "mine").unwrap();
    fs::create_dir_all(&home.native).unwrap();
    fs::write(home.native.join("config.toml"), "shared").unwrap();
    let link = Path::new("../../../../../elsewhere");
    symlink(link, home.named.join("config.toml")).unwrap();
    let original = home.named.join("config.toml").canonicalize().unwrap();
    let report = run_unguarded(&home, false);
    let aside = home.aside().join("config.toml");
    assert_eq!(report.set_aside.len(), 1);
    assert_eq!(
        fs::read_link(&aside).unwrap(),
        home.named.canonicalize().unwrap().join(link)
    );
    assert_eq!(aside.canonicalize().unwrap(), original);
    assert_eq!(fs::read_to_string(aside).unwrap(), "mine");
}

#[test]
fn same_home_through_symlink_refuses_without_changes() {
    let temp = tempfile::tempdir().unwrap();
    let native = temp.path().join("native");
    let named = temp.path().join("named");
    fs::create_dir(&native).unwrap();
    symlink(&native, &named).unwrap();
    let account: LoginKey = "codex@work".parse().unwrap();
    let error = reconcile_homes(
        &Homes {
            adapter: super::super::definition_by_kind("codex").unwrap(),
            account: &account,
            named: &named,
            default: &native,
            user: Some(temp.path()),
            shared: true,
            lock: &temp.path().join("account.lock"),
            daemon_writes: &|| DaemonSessions::Clear,
        },
        &|| Some(0),
    )
    .unwrap_err();
    assert!(matches!(error, ShareErr::SameHome { .. }));
    assert!(names(&native).is_empty());
    assert_eq!(fs::read_link(named).unwrap(), native);
}

#[test]
fn absent_homes_are_compared_through_their_existing_parents() {
    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real");
    fs::create_dir(&real).unwrap();
    let alias = temp.path().join("alias");
    symlink(&real, &alias).unwrap();
    let native = real.join("native");
    let same = [&native, &alias.join("native")].map(|named| {
        matches!(
            check_distinct_homes(named, &native),
            Err(ShareErr::SameHome { .. })
        )
    });
    assert_eq!(same, [true, true]);
    check_distinct_homes(&alias.join("other"), &native).unwrap();
}

#[test]
fn a_shared_account_links_history_neither_home_holds_yet() {
    for (kind, history) in [
        ("claude", &["projects"][..]),
        ("codex", &["sessions", "archived_sessions"][..]),
    ] {
        let home = Fixture::new(kind);
        let report = home.run(true);
        for name in history {
            assert!(report.linked.iter().any(|linked| linked == name), "{kind}");
            assert_eq!(
                fs::read_link(home.named.join(name)).unwrap(),
                Path::new("../native").join(name),
                "{kind}"
            );
            assert!(home.native.join(name).is_dir(), "{kind}");
        }

        let solo = home.sibling("solo");
        solo.run(false);
        for name in history {
            assert!(
                fs::symlink_metadata(solo.named.join(name)).is_err(),
                "{kind}"
            );
        }
    }
}

#[test]
fn unlinking_a_directory_under_live_agents_refuses_and_leaves_the_link() {
    let home = Fixture::new("codex");
    fs::create_dir_all(home.native.join("sessions")).unwrap();
    fs::write(home.native.join("history.jsonl"), "typed").unwrap();
    home.run(true);
    let before = names(&home.named);
    for agents in [Some(1), None] {
        let error = home.run_with(false, agents).unwrap_err();
        let text = error.to_string();
        assert!(text.contains("cannot unlink `"), "{text}");
        assert!(text.contains("codex@work"), "{text}");
        assert!(
            text.contains("remove `history = \"standalone\"` from `[accounts.codex.work]`"),
            "{text}"
        );
        assert_eq!(text.contains("1 live agent(s)"), agents.is_some(), "{text}");
        assert_eq!(names(&home.named), before);
        assert_eq!(
            fs::read_link(home.named.join("sessions")).unwrap(),
            Path::new("../native/sessions")
        );
    }
    assert!(!home.run_with(false, Some(0)).unwrap().unlinked.is_empty());
}

#[test]
fn a_link_to_a_directory_elsewhere_is_not_set_aside_under_live_agents() {
    let home = Fixture::new("claude");
    let elsewhere = home.named.parent().unwrap().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    symlink(&elsewhere, home.named.join("projects")).unwrap();
    let error = home.run_with(true, Some(1)).unwrap_err();
    assert!(
        matches!(&error, ShareErr::LiveAgents { entry, .. } if entry == "projects"),
        "{error}"
    );
    assert_eq!(
        fs::read_link(home.named.join("projects")).unwrap(),
        elsewhere
    );
}

#[test]
fn a_failure_after_a_set_aside_still_names_what_moved() {
    let home = Fixture::new("claude");
    fs::create_dir(&home.native).unwrap();
    for dir in [&home.native, &home.named] {
        fs::write(dir.join("CLAUDE.md"), "memory").unwrap();
    }
    fs::write(home.native.join("skills"), "not a directory").unwrap();
    let text = home.run_with(false, Some(0)).unwrap_err().to_string();
    let aside = home.aside().join("CLAUDE.md");
    assert!(aside.is_file());
    assert!(text.contains("skills"), "{text}");
    assert!(
        text.contains(&format!(
            "moved {} aside to {}",
            home.named.join("CLAUDE.md").display(),
            aside.display()
        )),
        "{text}"
    );
}

#[test]
fn two_accounts_moving_one_name_into_the_default_home_overwrite_nothing() {
    let work = Fixture::new("codex");
    let team = work.sibling("team");
    assert_eq!(
        crate::disk::paths::account_lock(&work.account.kind),
        crate::disk::paths::account_lock(&team.account.kind)
    );
    assert_ne!(
        crate::disk::paths::account_lock(&work.account.kind),
        crate::disk::paths::account_lock(&AgentKind::new_unchecked("claude"))
    );
    fs::write(work.named.join("history.jsonl"), "work").unwrap();
    fs::write(team.named.join("history.jsonl"), "team").unwrap();
    let reports: Vec<ShareReport> = std::thread::scope(|scope| {
        let runs: Vec<_> = [&work, &team, &work, &team]
            .map(|home| scope.spawn(|| home.run(true)))
            .into_iter()
            .collect();
        runs.into_iter().map(|run| run.join().unwrap()).collect()
    });
    let moved = reports
        .iter()
        .filter(|report| report.moved.iter().any(|name| name == "history.jsonl"))
        .count();
    let set_aside: Vec<_> = reports
        .iter()
        .flat_map(|report| &report.set_aside)
        .collect();
    assert_eq!((moved, set_aside.len()), (1, 1), "{set_aside:?}");
    let kept = fs::read_to_string(work.native.join("history.jsonl")).unwrap();
    let aside = fs::read_to_string(&set_aside[0].1).unwrap();
    let mut both = [kept.as_str(), aside.as_str()];
    both.sort_unstable();
    assert_eq!(both, ["team", "work"]);
}

fn run_unguarded(home: &Fixture, shared: bool) -> ShareReport {
    reconcile_homes(
        &Homes {
            adapter: super::super::definition_by_kind(home.account.kind.as_str()).unwrap(),
            account: &home.account,
            named: &home.named,
            default: &home.native,
            user: Some(&home.user),
            shared,
            lock: &home.lock,
            daemon_writes: &|| panic!("an unshared name never waits on a daemon"),
        },
        &|| -> Option<usize> { panic!("an unshared name never waits on live agents") },
    )
    .unwrap()
}

#[test]
fn only_dotted_lock_and_tmp_components_are_unshared() {
    let codex = super::super::definition_by_kind("codex").unwrap();
    let claude = super::super::definition_by_kind("claude").unwrap();
    for name in [
        ".oauth_refresh.lock",
        ".oauth_refresh.lock.owner",
        ".sqlite-maintenance.lock",
        "session_index.jsonl.tmp",
        "settings.json.tmp.123.ab",
    ] {
        assert!(is_unshared(codex, name), "{name}");
        assert!(is_unshared(claude, name), "{name}");
    }
    for name in [
        ".last-update-result.json",
        "policy-limits.json",
        "remote-settings.json",
        "mcp-needs-auth-cache.json",
        "rm-guard",
    ] {
        assert!(is_unshared(claude, name), "{name}");
        assert!(!is_unshared(codex, name), "{name}");
    }
    assert!(is_unshared(codex, "mention_usage.json"));
    assert!(!is_unshared(claude, "mention_usage.json"));
    for name in [
        ".tmp",
        "tmp",
        "thread-writer-locks",
        "mcp-oauth-locks",
        ".lockfile",
        "notes.locked",
        ".lock",
        "rm-guard-extra",
    ] {
        assert!(!is_unshared(codex, name), "{name}");
        assert!(!is_unshared(claude, name), "{name}");
    }
}

#[test]
fn a_lock_or_temp_file_in_either_home_is_never_linked() {
    let launch = Fixture::new("codex");
    fs::create_dir_all(launch.native.join(".oauth_refresh.lock")).unwrap();
    fs::create_dir_all(launch.native.join("thread-writer-locks")).unwrap();
    fs::create_dir_all(launch.native.join(".tmp")).unwrap();
    for file in [".sqlite-maintenance.lock", "session_index.jsonl.tmp"] {
        fs::write(launch.native.join(file), file).unwrap();
    }
    let report = launch.run_with(true, Some(2)).unwrap();
    assert!(report.warnings().is_empty(), "{report}");
    for name in [
        ".oauth_refresh.lock",
        ".sqlite-maintenance.lock",
        "session_index.jsonl.tmp",
    ] {
        assert!(
            fs::symlink_metadata(launch.named.join(name)).is_err(),
            "{name}"
        );
    }
    for name in ["thread-writer-locks", ".tmp"] {
        assert_eq!(
            fs::read_link(launch.named.join(name)).unwrap(),
            Path::new("../native").join(name)
        );
    }

    let add = Fixture::new("claude");
    fs::create_dir(add.named.join(".oauth_refresh.lock")).unwrap();
    let report = run_unguarded(&add, true);
    assert!(report.moved.is_empty() && report.warnings().is_empty());
    assert!(
        fs::symlink_metadata(add.named.join(".oauth_refresh.lock"))
            .unwrap()
            .is_dir()
    );
    assert!(!add.native.join(".oauth_refresh.lock").exists());
}

#[test]
fn a_real_lock_in_both_homes_is_no_conflict_in_either_mode() {
    for shared in [true, false] {
        let home = Fixture::new("claude");
        for dir in [&home.native, &home.named] {
            fs::create_dir_all(dir.join(".oauth_refresh.lock")).unwrap();
        }
        let report = run_unguarded(&home, shared);
        assert!(report.set_aside.is_empty(), "{shared}");
        assert!(report.warnings().is_empty(), "{shared}");
        assert!(!home.named.join(ASIDE_DIR).exists(), "{shared}");
        for dir in [&home.native, &home.named] {
            assert!(
                fs::symlink_metadata(dir.join(".oauth_refresh.lock"))
                    .unwrap()
                    .is_dir(),
                "{shared}"
            );
        }
    }
}

#[test]
fn a_link_at_an_unshared_name_is_removed_under_any_live_count() {
    for (kind, shared, agents) in [
        ("claude", true, Some(2)),
        ("claude", true, None),
        ("claude", false, Some(2)),
        ("claude", false, None),
        ("codex", true, Some(2)),
        ("codex", true, None),
        ("codex", false, Some(2)),
        ("codex", false, None),
        ("grok", true, Some(2)),
        ("grok", true, None),
        ("grok", false, Some(2)),
        ("grok", false, None),
    ] {
        let home = Fixture::new(kind);
        let private_names = match kind {
            "codex" => ["models_cache.json", "mention_usage.json"],
            "grok" => ["auth.json", "worktrees.db-wal"],
            _ => [".last-update-result.json", "policy-limits.json.stamp.json"],
        };
        fs::create_dir_all(home.native.join(".oauth_refresh.lock")).unwrap();
        for private_name in private_names {
            fs::write(home.native.join(private_name), "update").unwrap();
        }
        let links = [
            (".oauth_refresh.lock", true),
            (private_names[0], false),
            (private_names[1], false),
            (".oauth_refresh.lock.owner", true),
            ("settings.json.tmp.123.ab", false),
        ];
        for (name, absolute) in links {
            let target = if absolute {
                home.native.join(name)
            } else {
                Path::new("../native").join(name)
            };
            symlink(target, home.named.join(name)).unwrap();
        }

        let report = home.run_with(shared, agents).unwrap();
        let warnings = report.warnings();
        assert_eq!(warnings.len(), links.len(), "{warnings:?}");
        for (name, _) in links {
            assert!(
                fs::symlink_metadata(home.named.join(name)).is_err(),
                "{name}"
            );
            let slot = home.named.join(name).display().to_string();
            let warning = warnings
                .iter()
                .find(|warning| warning.contains(&format!("{slot} ")))
                .unwrap_or_else(|| panic!("no warning names {slot}: {warnings:?}"));
            assert!(warning.contains(&format!("{kind}@work")), "{warning}");
            assert!(
                warning.contains(&home.native.display().to_string()),
                "{warning}"
            );
            assert!(report.to_string().contains(warning), "{report}");
        }
        assert!(report.unlinked.is_empty(), "{:?}", report.unlinked);
        assert!(home.native.join(".oauth_refresh.lock").is_dir());
        for private_name in private_names {
            assert_eq!(
                fs::read_to_string(home.native.join(private_name)).unwrap(),
                "update"
            );
        }

        let before = names(&home.named);
        let again = home.run_with(shared, agents).unwrap();
        assert!(again.warnings().is_empty(), "{again}");
        assert!(again.linked.is_empty() && again.unlinked.is_empty());
        assert_eq!(names(&home.named), before);
    }
}

#[test]
fn claude_rm_guard_and_mcp_auth_cache_stay_unshared_under_live_agents() {
    for shared in [true, false] {
        let both = Fixture::new("claude");
        fs::create_dir_all(both.native.join("rm-guard/4810")).unwrap();
        fs::create_dir_all(both.named.join("rm-guard/4810")).unwrap();
        fs::write(both.native.join("rm-guard/4810/rm"), "default-rm").unwrap();
        fs::write(both.named.join("rm-guard/4810/rm"), "account-rm").unwrap();
        fs::write(both.native.join("mcp-needs-auth-cache.json"), "default").unwrap();
        fs::write(both.named.join("mcp-needs-auth-cache.json"), "account").unwrap();
        fs::write(both.native.join("history.jsonl"), "shared-history").unwrap();

        let report = run_unguarded(&both, shared);
        assert!(report.set_aside.is_empty(), "{shared}: {report}");
        assert!(report.warnings().is_empty(), "{shared}: {report}");
        assert!(report.maintenance().is_none(), "{shared}: {report}");
        assert!(!both.named.join(ASIDE_DIR).exists(), "{shared}");
        assert_eq!(
            fs::symlink_metadata(both.named.join("history.jsonl"))
                .is_ok_and(|meta| meta.is_symlink()),
            shared,
            "{shared}"
        );
        assert!(
            fs::symlink_metadata(both.named.join("rm-guard"))
                .unwrap()
                .is_dir(),
            "{shared}"
        );
        assert_eq!(
            fs::read_to_string(both.named.join("rm-guard/4810/rm")).unwrap(),
            "account-rm"
        );
        assert_eq!(
            fs::read_to_string(both.native.join("rm-guard/4810/rm")).unwrap(),
            "default-rm"
        );
        assert!(
            fs::symlink_metadata(both.named.join("mcp-needs-auth-cache.json"))
                .unwrap()
                .is_file(),
            "{shared}"
        );
        assert_eq!(
            fs::read_to_string(both.named.join("mcp-needs-auth-cache.json")).unwrap(),
            "account"
        );
        assert_eq!(
            fs::read_to_string(both.native.join("mcp-needs-auth-cache.json")).unwrap(),
            "default"
        );

        let stale = Fixture::new("claude");
        fs::create_dir_all(stale.native.join("rm-guard/4810")).unwrap();
        fs::write(stale.native.join("rm-guard/4810/rm"), "default-rm").unwrap();
        fs::write(stale.native.join("mcp-needs-auth-cache.json"), "default").unwrap();
        fs::write(stale.native.join("history.jsonl"), "shared-history").unwrap();
        for name in ["rm-guard", "mcp-needs-auth-cache.json"] {
            symlink(Path::new("../native").join(name), stale.named.join(name)).unwrap();
        }

        let report = run_unguarded(&stale, shared);
        assert!(report.unlinked.is_empty(), "{:?}", report.unlinked);
        assert!(report.launch_warnings().is_empty(), "{report}");
        let quiet = report.maintenance().expect("removed links need upkeep");
        assert_eq!(quiet.removed, ["mcp-needs-auth-cache.json", "rm-guard"]);
        assert!(quiet.aside_dir.is_none());
        assert!(quiet.set_aside.is_empty() && quiet.repeated.is_empty());
        let expected_warnings: Vec<String> = ["mcp-needs-auth-cache.json", "rm-guard"]
            .into_iter()
            .map(|name| {
                format!(
                    "claude@work account: removed the link {} into {}; that name is per-account and no longer shared",
                    stale.named.join(name).display(),
                    stale.native.display()
                )
            })
            .collect();
        assert_eq!(report.warnings(), expected_warnings);
        for name in ["mcp-needs-auth-cache.json", "rm-guard"] {
            assert!(
                fs::symlink_metadata(stale.named.join(name)).is_err(),
                "{shared} {name}"
            );
        }
        assert_eq!(
            fs::symlink_metadata(stale.named.join("history.jsonl"))
                .is_ok_and(|meta| meta.is_symlink()),
            shared,
            "{shared}"
        );
        assert_eq!(
            fs::read_to_string(stale.native.join("rm-guard/4810/rm")).unwrap(),
            "default-rm"
        );
        assert_eq!(
            fs::read_to_string(stale.native.join("mcp-needs-auth-cache.json")).unwrap(),
            "default"
        );

        let again = run_unguarded(&stale, shared);
        assert!(again.warnings().is_empty(), "{again}");
        assert!(again.maintenance().is_none(), "{again}");
    }

    let account_only = Fixture::new("claude");
    fs::create_dir_all(account_only.named.join("rm-guard/4810")).unwrap();
    fs::write(account_only.named.join("rm-guard/4810/rm"), "account-rm").unwrap();
    fs::write(
        account_only.named.join("mcp-needs-auth-cache.json"),
        "account",
    )
    .unwrap();
    let moved = run_unguarded(&account_only, true);
    assert!(
        moved.moved.is_empty() && moved.warnings().is_empty(),
        "{moved}"
    );
    assert!(
        fs::symlink_metadata(account_only.named.join("rm-guard"))
            .unwrap()
            .is_dir()
    );
    assert!(
        fs::symlink_metadata(account_only.named.join("mcp-needs-auth-cache.json"))
            .unwrap()
            .is_file()
    );
    assert!(!account_only.native.join("rm-guard").exists());
    assert!(
        !account_only
            .native
            .join("mcp-needs-auth-cache.json")
            .exists()
    );

    let native_only = Fixture::new("claude");
    fs::create_dir_all(native_only.native.join("rm-guard/4810")).unwrap();
    fs::write(native_only.native.join("rm-guard/4810/rm"), "default-rm").unwrap();
    fs::write(
        native_only.native.join("mcp-needs-auth-cache.json"),
        "default",
    )
    .unwrap();
    let linked = run_unguarded(&native_only, true);
    assert!(linked.warnings().is_empty(), "{linked}");
    assert!(fs::symlink_metadata(native_only.named.join("rm-guard")).is_err());
    assert!(fs::symlink_metadata(native_only.named.join("mcp-needs-auth-cache.json")).is_err());
}

#[test]
fn a_link_at_an_unshared_name_that_points_elsewhere_survives() {
    for shared in [true, false] {
        let home = Fixture::new("claude");
        let elsewhere = home.named.parent().unwrap().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(home.native.join(".oauth_refresh.lock")).unwrap();
        symlink(&elsewhere, home.named.join(".oauth_refresh.lock")).unwrap();
        let report = run_unguarded(&home, shared);
        assert!(report.warnings().is_empty(), "{report}");
        assert_eq!(
            fs::read_link(home.named.join(".oauth_refresh.lock")).unwrap(),
            elsewhere
        );
    }
}

fn contents(home: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut pending = vec![home.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let kind = fs::symlink_metadata(&path).unwrap().file_type();
            let what = if kind.is_symlink() {
                format!("-> {}", fs::read_link(&path).unwrap().display())
            } else if kind.is_dir() {
                pending.push(path.clone());
                "dir".to_owned()
            } else {
                fs::read_to_string(&path).unwrap()
            };
            found.push((path, what));
        }
    }
    found.sort();
    found
}

fn live(sessions: usize) -> DaemonSessions {
    DaemonSessions::Live(NonZeroUsize::new(sessions).unwrap())
}

const TOGGLE: &str =
    "`rimz config set remote_control.codex false`, rerun, then set it back to `true`";

#[test]
fn a_daemon_refuses_a_directory_set_aside_only_while_it_holds_or_hides_sessions() {
    let home = Fixture::new("codex");
    fs::create_dir_all(home.native.join("sessions")).unwrap();
    fs::create_dir_all(home.named.join("sessions/2026")).unwrap();
    fs::write(home.named.join("sessions/2026/rollout.jsonl"), "live").unwrap();
    fs::write(home.named.join("history.jsonl"), "account").unwrap();
    fs::write(home.native.join("history.jsonl"), "default").unwrap();
    let before = contents(&home.named);
    let native = home.native.display();

    let error = home.run_under(true, Some(0), live(2)).unwrap_err();
    assert!(
        matches!(&error, ShareErr::LiveDaemon { entry, .. } if entry == "sessions"),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        format!(
            "cannot share `sessions` of codex@work with {native}: the remote-control daemon on the account holds 2 live session(s) that write to the copy in its home, which would move aside under them; close them in the remote client and rerun once the daemon has unloaded them, or stop the daemon with {TOGGLE}, or set `history = \"standalone\"` under `[accounts.codex.work]`"
        )
    );
    let error = home
        .run_under(true, Some(0), DaemonSessions::Unknown)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "cannot share `sessions` of codex@work with {native}: the remote-control daemon on the account did not report its sessions, so it may write to the copy in its home, which would move aside under it; stop it with {TOGGLE}, or set `history = \"standalone\"` under `[accounts.codex.work]`"
        )
    );
    assert_eq!(contents(&home.named), before);

    for agents in [Some(1), None] {
        for daemon in [DaemonSessions::Clear, live(1), DaemonSessions::Unknown] {
            let error = home.run_under(true, agents, daemon).unwrap_err();
            assert!(matches!(error, ShareErr::LiveAgents { .. }), "{error}");
        }
    }
    assert_eq!(contents(&home.named), before);

    let report = home
        .run_under(true, Some(0), DaemonSessions::Clear)
        .unwrap();
    assert!(
        report
            .set_aside
            .contains(&(home.named.join("sessions"), home.aside().join("sessions")))
    );
}

#[test]
fn a_daemon_refuses_the_unlink_of_a_directory_only_while_it_holds_or_hides_sessions() {
    let home = Fixture::new("codex");
    fs::create_dir_all(home.native.join("sessions")).unwrap();
    fs::write(home.native.join("history.jsonl"), "typed").unwrap();
    home.run(true);
    let before = contents(&home.named);
    let native = home.native.display();

    let error = home.run_under(false, Some(0), live(1)).unwrap_err();
    let ShareErr::LiveDaemonUnlink { entry, .. } = &error else {
        panic!("{error}");
    };
    assert_eq!(
        error.to_string(),
        format!(
            "cannot unlink `{entry}` of codex@work from {native}: the remote-control daemon on the account holds 1 live session(s) that write through that link, which would be removed under them; close them in the remote client and rerun once the daemon has unloaded them, or stop the daemon with {TOGGLE}, or remove `history = \"standalone\"` from `[accounts.codex.work]`"
        )
    );
    let error = home
        .run_under(false, Some(0), DaemonSessions::Unknown)
        .unwrap_err();
    let ShareErr::LiveDaemonUnlink { entry, .. } = &error else {
        panic!("{error}");
    };
    assert_eq!(
        error.to_string(),
        format!(
            "cannot unlink `{entry}` of codex@work from {native}: the remote-control daemon on the account did not report its sessions, so it may write through that link, which would be removed under it; stop it with {TOGGLE}, or remove `history = \"standalone\"` from `[accounts.codex.work]`"
        )
    );
    assert_eq!(contents(&home.named), before);
    for agents in [Some(1), None] {
        for daemon in [DaemonSessions::Clear, live(1), DaemonSessions::Unknown] {
            let error = home.run_under(false, agents, daemon).unwrap_err();
            assert!(
                matches!(error, ShareErr::LiveAgentsUnlink { .. }),
                "{error}"
            );
        }
    }
    assert_eq!(contents(&home.named), before);

    assert!(
        !home
            .run_under(false, Some(0), DaemonSessions::Clear)
            .unwrap()
            .unlinked
            .is_empty()
    );
}

#[test]
fn a_standalone_antigravity_account_keeps_links_into_the_default_home() {
    let home = Fixture::new("antigravity");
    fs::create_dir_all(home.native.join("brain")).unwrap();
    for name in ["brain", "custom.lock"] {
        symlink(home.native.join(name), home.named.join(name)).unwrap();
    }
    let report = home.run(false);
    assert_eq!(names(&home.named), ["brain", "custom.lock"]);
    assert_eq!(report.to_string(), "");
}

#[test]
fn reconciling_a_shared_antigravity_account_sets_non_login_entries_aside_without_links() {
    let home = Fixture::new("antigravity");
    fs::create_dir_all(home.native.join("conversations")).unwrap();
    fs::write(
        home.native.join("antigravity-oauth-token"),
        "{\"default\":1}",
    )
    .unwrap();
    fs::write(home.native.join("settings.json"), "{\"theme\":\"default\"}").unwrap();
    fs::write(home.native.join("conversations/default.db"), "d").unwrap();

    fs::create_dir_all(home.named.join("conversations")).unwrap();
    fs::create_dir_all(home.named.join("brain/s1")).unwrap();
    fs::write(home.named.join("antigravity-oauth-token"), "{\"work\":1}").unwrap();
    fs::write(home.named.join("installation_id"), "work-id").unwrap();
    fs::write(home.named.join("conversations/work.db"), "w").unwrap();
    fs::write(home.named.join("brain/s1/transcript.jsonl"), "{}\n").unwrap();
    fs::write(home.named.join("settings.json"), "{\"theme\":\"work\"}").unwrap();
    fs::write(home.named.join("rimz-statusline.json"), "{}").unwrap();
    fs::write(home.named.join("history.jsonl"), "h\n").unwrap();
    fs::write(home.named.join("pending.lock"), "l").unwrap();
    symlink("log/cli.log", home.named.join("cli.log")).unwrap();

    let native_before = contents(&home.native);
    let report = home.run(true);

    assert!(report.linked.is_empty(), "{:?}", report.linked);
    assert!(report.moved.is_empty(), "{:?}", report.moved);
    assert_eq!(
        names(&home.named),
        vec![".rimz-aside", "antigravity-oauth-token", "installation_id"]
    );
    assert_eq!(
        fs::read_to_string(home.named.join("antigravity-oauth-token")).unwrap(),
        "{\"work\":1}"
    );
    assert_eq!(
        fs::read_to_string(home.named.join("installation_id")).unwrap(),
        "work-id"
    );
    assert_eq!(contents(&home.native), native_before);

    let aside = home.aside();
    assert_eq!(
        fs::read_to_string(aside.join("conversations/work.db")).unwrap(),
        "w"
    );
    assert_eq!(
        fs::read_to_string(aside.join("brain/s1/transcript.jsonl")).unwrap(),
        "{}\n"
    );
    assert_eq!(
        fs::read_to_string(aside.join("settings.json")).unwrap(),
        "{\"theme\":\"work\"}"
    );
    assert!(aside.join("rimz-statusline.json").is_file());
    assert!(aside.join("history.jsonl").is_file());
    assert!(aside.join("pending.lock").is_file());
    assert!(
        fs::symlink_metadata(aside.join("cli.log"))
            .unwrap()
            .is_symlink()
    );

    let stamps_before = names(&home.named.join(ASIDE_DIR));
    let again = home.run(true);
    assert!(again.set_aside.is_empty(), "{:?}", again.set_aside);
    assert!(again.warnings().is_empty(), "{:?}", again.warnings());
    assert_eq!(names(&home.named.join(ASIDE_DIR)), stamps_before);
    assert_eq!(contents(&home.native), native_before);
}

#[test]
fn reconciling_a_shared_antigravity_account_creates_placeholder_and_refuses_live_agents_or_errors()
{
    let home = Fixture::new("antigravity");
    assert!(!home.native.exists());
    let report = home.run(true);
    assert!(report.linked.is_empty(), "{:?}", report.linked);
    assert!(!home.native.exists());
    let token = home.named.join("antigravity-oauth-token");
    assert!(token.is_file());
    assert_eq!(fs::metadata(&token).unwrap().len(), 0);
    assert_eq!(names(&home.named), vec!["antigravity-oauth-token"]);

    fs::create_dir_all(home.named.join("conversations")).unwrap();
    fs::write(home.named.join("conversations/c.db"), "c").unwrap();
    let error = home.run_with(true, Some(1)).unwrap_err();
    assert!(
        matches!(error, ShareErr::LiveAgents { ref entry, .. } if entry == "conversations"),
        "{error}"
    );
    assert!(home.named.join("conversations/c.db").is_file());
    assert!(!home.named.join(ASIDE_DIR).exists());

    for as_symlink in [false, true] {
        let bad = Fixture::new("antigravity");
        fs::create_dir_all(bad.named.join("conversations")).unwrap();
        fs::write(bad.named.join("conversations/c.db"), "keep").unwrap();
        fs::write(bad.named.join("settings.json"), "{\"keep\":true}").unwrap();
        let bad_token = bad.named.join("antigravity-oauth-token");
        if as_symlink {
            let target = bad.named.join("other-token");
            fs::write(&target, "tok").unwrap();
            symlink(&target, &bad_token).unwrap();
        } else {
            fs::create_dir(&bad_token).unwrap();
        }
        let error = bad.run_with(true, Some(0)).unwrap_err();
        let text = error.to_string();
        assert!(
            matches!(error, ShareErr::Io { ref path, .. } if path == &bad_token),
            "{text}"
        );
        assert!(text.contains(&bad_token.display().to_string()), "{text}");
        assert!(
            bad.named.join("conversations/c.db").is_file(),
            "conversations must not move aside when placeholder slot is invalid"
        );
        assert!(
            bad.named.join("settings.json").is_file(),
            "settings.json must not move aside when placeholder slot is invalid"
        );
        assert!(
            !bad.named.join(ASIDE_DIR).exists(),
            "no .rimz-aside directory may be created before placeholder validation"
        );
    }
}

#[test]
fn grok_reconcile_shares_declared_settings_and_keeps_credentials_daemon_and_history_private() {
    let temp = tempfile::tempdir().unwrap();
    let user = temp.path().join("user");
    let native = user.join(".grok");
    let named = temp.path().join("grok-work");
    fs::create_dir_all(&native).unwrap();
    fs::create_dir_all(&named).unwrap();

    fs::write(native.join("config.toml"), "model = 'grok-4.7'\n").unwrap();
    fs::write(native.join("trusted_folders.toml"), "trusted = []\n").unwrap();
    fs::write(native.join("keybindings.toml"), "").unwrap();
    fs::write(native.join("sandbox.toml"), "").unwrap();
    fs::write(native.join("hooks-paths"), "").unwrap();
    fs::write(native.join("unlisted.txt"), "default-only").unwrap();
    fs::create_dir_all(native.join("hooks")).unwrap();
    fs::create_dir_all(native.join("agent-host/sessions/s1")).unwrap();
    fs::create_dir_all(native.join("daemon")).unwrap();
    for private in [
        "auth.json",
        "mcp_credentials.json",
        "managed_config.toml",
        "requirements.toml",
        "worktrees.db",
        "worktrees.db-shm",
        "worktrees.db-wal",
    ] {
        fs::write(native.join(private), "default").unwrap();
    }
    fs::write(named.join("auth.json"), "work-auth").unwrap();
    fs::create_dir_all(named.join("agent-host/sessions/work-s1")).unwrap();
    fs::write(named.join("managed_config.toml"), "work-policy").unwrap();
    for stale in [
        "mcp_credentials.json",
        "daemon",
        "requirements.toml",
        "worktrees.db-shm",
        "worktrees.db-wal",
    ] {
        symlink(native.join(stale), named.join(stale)).unwrap();
    }

    let accounts: crate::config::AccountsConfig =
        toml::from_str(&format!("[grok.work]\nhome = {named:?}\n")).unwrap();
    let login = crate::agents::LoginCatalog::from_config(&accounts)
        .unwrap()
        .select(&AgentKind::new_unchecked("grok"), &"work".parse().unwrap())
        .unwrap();
    let ambient = BTreeMap::from([("HOME".to_owned(), user.display().to_string())]);
    let report = reconcile(&login, &ambient, &|| Some(0)).unwrap().unwrap();
    assert!(
        !login.shares_history(),
        "grok named account must reconcile in standalone mode"
    );

    let expected_shared = [
        "config.toml",
        "hooks-paths",
        "trusted_folders.toml",
        "keybindings.toml",
        "sandbox.toml",
        "hooks",
        "skills",
        "commands",
        "rules",
    ];
    for name in expected_shared {
        assert!(
            fs::symlink_metadata(named.join(name)).unwrap().is_symlink(),
            "{name} should be linked"
        );
    }
    assert!(
        fs::symlink_metadata(named.join("unlisted.txt")).is_err(),
        "standalone grok must not link unlisted names"
    );
    assert_eq!(
        fs::read_to_string(named.join("auth.json")).unwrap(),
        "work-auth"
    );
    assert_eq!(
        fs::read_to_string(named.join("managed_config.toml")).unwrap(),
        "work-policy"
    );
    assert!(named.join("agent-host/sessions/work-s1").is_dir());
    assert!(
        !fs::symlink_metadata(named.join("agent-host"))
            .unwrap()
            .is_symlink()
    );
    for stale in [
        "mcp_credentials.json",
        "daemon",
        "requirements.toml",
        "worktrees.db-shm",
        "worktrees.db-wal",
    ] {
        assert!(
            fs::symlink_metadata(named.join(stale)).is_err(),
            "stale link at {stale} must be removed"
        );
    }
    assert_eq!(report.repaired.len(), 5, "{:?}", report.repaired);

    fs::remove_file(named.join("auth.json")).unwrap();
    fs::remove_dir_all(named.join("agent-host")).unwrap();
    symlink(native.join("auth.json"), named.join("auth.json")).unwrap();
    symlink(native.join("agent-host"), named.join("agent-host")).unwrap();
    let repaired = reconcile(&login, &ambient, &|| Some(0)).unwrap().unwrap();
    assert_eq!(repaired.repaired.len(), 2, "{:?}", repaired.repaired);
    assert!(fs::symlink_metadata(named.join("auth.json")).is_err());
    assert!(fs::symlink_metadata(named.join("agent-host")).is_err());
}

#[cfg(unix)]
#[test]
fn non_utf8_top_level_entries_are_left_untouched() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let home = Fixture::new("codex");
    fs::create_dir_all(&home.native).unwrap();
    let non_utf8_named = OsStr::from_bytes(b"named-\xff-entry");
    let non_utf8_native = OsStr::from_bytes(b"native-\xfe-entry");
    fs::write(home.named.join(non_utf8_named), "local").unwrap();
    fs::write(home.native.join(non_utf8_native), "native").unwrap();

    let report = home.run(true);

    assert!(
        !fs::symlink_metadata(home.named.join(non_utf8_named))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(home.named.join(non_utf8_named)).unwrap(),
        "local"
    );
    assert!(fs::symlink_metadata(home.native.join(non_utf8_named)).is_err());
    assert!(fs::symlink_metadata(home.named.join(non_utf8_native)).is_err());
    assert!(
        !report
            .linked
            .iter()
            .any(|name| name.contains("named-") || name.contains("native-")),
        "{report:?}"
    );
    assert!(report.moved.is_empty(), "{report}");
    assert!(report.set_aside.is_empty(), "{report}");
}

#[test]
fn dangling_stale_links_into_the_default_home_are_unlinked() {
    let home = Fixture::new("codex");
    let rel_slot = home.named.join("stale-rel");
    let abs_slot = home.named.join("stale-abs");
    let outside_slot = home.named.join("outside-dangling");
    symlink("../native/./missing", &rel_slot).unwrap();
    symlink(home.native.join("also-missing"), &abs_slot).unwrap();
    symlink(home.user.join("elsewhere/missing"), &outside_slot).unwrap();

    let report = home.run(false);

    assert!(fs::symlink_metadata(&rel_slot).is_err());
    assert!(fs::symlink_metadata(&abs_slot).is_err());
    assert!(fs::symlink_metadata(&outside_slot).unwrap().is_symlink());
    assert_eq!(report.unlinked, ["stale-abs", "stale-rel"]);
}
