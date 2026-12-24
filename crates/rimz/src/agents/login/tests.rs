use super::*;

fn reset_config() -> crate::config::MachineConfig {
    crate::config::MachineConfig {
        accounts: toml::from_str("[codex.work]\nhome = \"/srv/work\"\n[codex.team]\nhome = \"/srv/team\"\n[use]\ncodex = \"work\"\n").unwrap(),
        ..Default::default()
    }
}

fn project_accounts(root: &Path, value: &str) {
    std::fs::create_dir_all(root.join(".rimz")).unwrap();
    std::fs::write(root.join(".rimz/config.toml"), value).unwrap();
}

#[test]
fn legacy_only_config_refuses_inheritance_but_allows_a_default_pin() {
    if std::env::var_os("RIMZ_TEST_LEGACY_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "agents::login::tests::legacy_only_config_refuses_inheritance_but_allows_a_default_pin", "--nocapture"])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
            .env("RIMZ_UNIT_TEST_XDG_STATE_HOME", home.path().join("state"))
            .env("RIMZ_TEST_LEGACY_HOME", "1")
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let legacy = PathBuf::from(
        std::env::var_os("RIMZ_UNIT_TEST_XDG_STATE_HOME").expect("isolated test state"),
    )
    .join("rimz");
    std::fs::create_dir_all(&legacy).unwrap();
    let config = crate::config::MachineConfig::load_lenient();
    let root = tempfile::tempdir().unwrap();
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let following = resolve_room_accounts(&RoomLogins::new(), root.path(), &config);
    let error = following
        .login(&kind, &config.accounts)
        .unwrap_err()
        .to_string();
    assert!(error.contains("legacy RimZ roots"), "{error}");
    let pins = RoomLogins::from([(kind.clone(), crate::ids::LoginName::default_login())]);
    let pinned = resolve_room_accounts(&pins, root.path(), &config);
    assert!(
        pinned
            .login(&kind, &config.accounts)
            .unwrap()
            .name()
            .is_default()
    );
}

#[test]
fn inherited_selection_reports_each_layer() {
    let root = tempfile::tempdir().unwrap();
    let kind = crate::ids::AgentKind::new_unchecked("codex");
    let mut config = reset_config();
    assert_eq!(
        inherited_selection(root.path(), &config, &kind).unwrap(),
        ("work".parse().unwrap(), LoginSource::Machine)
    );
    config.accounts.use_accounts.clear();
    assert_eq!(
        inherited_selection(root.path(), &config, &kind).unwrap(),
        (
            crate::ids::LoginName::default_login(),
            LoginSource::Provider
        )
    );
    config
        .accounts
        .use_accounts
        .insert(kind.clone(), "missing".parse().unwrap());
    project_accounts(root.path(), "[accounts]\ncodex = \"team\"\n");
    crate::trust::grant(root.path()).unwrap();
    assert_eq!(
        inherited_selection(root.path(), &config, &kind).unwrap(),
        ("team".parse().unwrap(), LoginSource::Project)
    );
}

#[test]
fn held_project_account_refuses_only_its_own_provider_with_grant_command() {
    let root = tempfile::tempdir().unwrap();
    let codex = crate::ids::AgentKind::new_unchecked("codex");
    let claude = crate::ids::AgentKind::new_unchecked("claude");
    let config = reset_config();
    project_accounts(root.path(), "[accounts]\nclaude = \"default\"\n");

    assert_eq!(
        inherited_selection(root.path(), &config, &codex).expect("other provider stays runnable"),
        ("work".parse().unwrap(), LoginSource::Machine)
    );
    let error = inherited_selection(root.path(), &config, &claude)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("account:claude") && error.contains("rimz trust grant account:claude"),
        "{error}"
    );

    crate::trust::grant_item(
        root.path(),
        &crate::trust::ItemId::new(crate::trust::ItemKind::Account, "claude"),
    )
    .unwrap();
    assert_eq!(
        inherited_selection(root.path(), &config, &claude).expect("granted provider applies"),
        (crate::ids::LoginName::default_login(), LoginSource::Project)
    );

    project_accounts(
        root.path(),
        "[accounts]\nclaude = \"default\"\ncodex = \"team\"\n",
    );
    assert_eq!(
        inherited_selection(root.path(), &config, &claude)
            .expect("granted provider unaffected by new sibling"),
        (crate::ids::LoginName::default_login(), LoginSource::Project)
    );
    let codex_error = inherited_selection(root.path(), &config, &codex)
        .unwrap_err()
        .to_string();
    assert!(
        codex_error.contains("account:codex")
            && codex_error.contains("rimz trust grant account:codex"),
        "{codex_error}"
    );

    project_accounts(root.path(), "[accounts]\nclaude = \"work\"\n");
    let changed_error = inherited_selection(root.path(), &config, &claude)
        .unwrap_err()
        .to_string();
    assert!(
        changed_error.contains("changed")
            && changed_error.contains("rimz trust grant account:claude"),
        "{changed_error}"
    );
}

#[test]
fn inherited_selection_refuses_unreadable_core_before_project_trust() {
    let root = tempfile::tempdir().unwrap();
    project_accounts(root.path(), "[accounts]\nclaude = \"default\"\n");
    let mut config = reset_config();
    config.notices.unreadable_files.insert(
        crate::config::MachineConfig::config_path(),
        "broken TOML".to_owned(),
    );
    let error = inherited_selection(
        root.path(),
        &config,
        &crate::ids::AgentKind::new_unchecked("codex"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("cannot resolve this room's account") && error.contains("broken TOML"),
        "{error}"
    );
}

fn inherited_selection(
    root: &Path,
    machine: &crate::config::MachineConfig,
    kind: &AgentKind,
) -> Result<(LoginName, LoginSource), RoomLoginErr> {
    let account = resolve_room_accounts(&RoomLogins::new(), root, machine).account(kind)?;
    Ok((account.name, account.source))
}

fn kind(value: &str) -> AgentKind {
    AgentKind::new_unchecked(value)
}

fn name(value: &str) -> LoginName {
    value.parse().expect("login name")
}

fn accounts(toml: &str) -> AccountsConfig {
    toml::from_str(toml).expect("accounts config")
}

#[test]
fn live_accounts_resolve_each_layer_and_follow_changes_without_moving_pins() {
    let root = tempfile::tempdir().unwrap();
    let mut machine = crate::config::MachineConfig {
        accounts: accounts(
            "[claude.work]\nhome = \"/srv/claude-work\"\n[codex.work]\nhome = \"/srv/codex-work\"\n[use]\nclaude = \"work\"\ncodex = \"work\"\n",
        ),
        ..Default::default()
    };
    let pins = RoomLogins::from([(kind("claude"), name("default"))]);
    let selected = resolve_room_accounts(&pins, root.path(), &machine);
    assert_eq!(selected.name(&kind("claude")).unwrap(), name("default"));
    assert_eq!(
        selected.source(&kind("claude")).unwrap(),
        LoginSource::Pinned
    );
    assert_eq!(selected.name(&kind("codex")).unwrap(), name("work"));
    assert_eq!(
        selected.source(&kind("codex")).unwrap(),
        LoginSource::Machine
    );
    machine.accounts.use_accounts.clear();
    let selected = resolve_room_accounts(&pins, root.path(), &machine);
    assert_eq!(
        selected.source(&kind("claude")).unwrap(),
        LoginSource::Pinned
    );
    assert_eq!(
        selected.source(&kind("codex")).unwrap(),
        LoginSource::Provider
    );
    std::fs::create_dir(root.path().join(".rimz")).unwrap();
    std::fs::write(
        root.path().join(".rimz/config.toml"),
        "[accounts]\ncodex = \"work\"\n",
    )
    .unwrap();
    crate::trust::grant(root.path()).unwrap();
    let selected = resolve_room_accounts(&pins, root.path(), &machine);
    assert_eq!(selected.name(&kind("codex")).unwrap(), name("work"));
    assert_eq!(
        selected.source(&kind("codex")).unwrap(),
        LoginSource::Project
    );
}

#[test]
fn live_account_refusals_are_per_kind_and_default_pins_need_no_core_or_trust() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".rimz")).unwrap();
    std::fs::write(
        root.path().join(".rimz/config.toml"),
        "[accounts]\ncodex = \"work\"\n",
    )
    .unwrap();
    let mut machine = crate::config::MachineConfig::default();
    let pins = RoomLogins::from([(kind("claude"), name("default"))]);
    let selected = resolve_room_accounts(&pins, root.path(), &machine);
    assert_eq!(selected.name(&kind("claude")).unwrap(), name("default"));
    assert!(
        selected
            .name(&kind("codex"))
            .unwrap_err()
            .to_string()
            .contains("rimz trust grant account:codex")
    );
    machine.notices.unreadable_files.insert(
        crate::config::MachineConfig::config_path(),
        "broken TOML".to_owned(),
    );
    let selected = resolve_room_accounts(&pins, root.path(), &machine);
    assert_eq!(selected.name(&kind("claude")).unwrap(), name("default"));
    let unavailable = RoomAccounts::unavailable(selected.name(&kind("codex")).unwrap_err());
    for selection in [&selected, &unavailable] {
        for kind in [kind("codex"), kind("unregistered")] {
            let error = selection.account(&kind).unwrap_err();
            let message = error.to_string();
            assert!(message.contains("broken TOML"), "{message}");
            assert_eq!(
                message
                    .matches("cannot resolve this room's account")
                    .count(),
                1
            );
            let RoomLoginErr::Resolution(inner) = error else {
                panic!("expected a shared resolution error");
            };
            assert!(
                !matches!(inner.as_ref(), RoomLoginErr::Resolution(_)),
                "resolution wrappers must not nest: {inner:?}"
            );
        }
    }
}

#[test]
fn reset_selection_validates_only_the_requested_kind() {
    let root = tempfile::tempdir().unwrap();
    let machine = crate::config::MachineConfig {
        accounts: accounts("[use]\nclaude = \"missing\"\n"),
        ..Default::default()
    };
    let selected = resolve_room_accounts(&RoomLogins::new(), root.path(), &machine);
    assert_eq!(selected.name(&kind("codex")).unwrap(), name("default"));
    let error = selected.name(&kind("claude")).unwrap_err().to_string();
    assert!(error.contains("selected by [accounts.use]"), "{error}");
}

#[test]
fn session_login_resolves_the_stamp_without_a_room_default() {
    let accounts = accounts("[claude.work]\nhome = \"/srv/work\"\n");
    let login = session_login(&kind("claude"), Some(&name("work")), &accounts).unwrap();
    assert_eq!(login.home(), Some(Path::new("/srv/work")));
    assert!(
        session_login(&kind("claude"), None, &accounts)
            .unwrap()
            .is_default()
    );
    assert!(matches!(
        session_login(&kind("claude"), Some(&name("missing")), &accounts),
        Err(RoomLoginErr::Login(LoginErr::Unknown { .. }))
    ));
}

fn assert_default_login_env(login: &ProviderLogin, key: &str) {
    for (exported, expected) in [
        ("/srv/work", None),
        ("/srv/elsewhere", Some("/srv/elsewhere")),
    ] {
        let ambient = BTreeMap::from([
            ("HOME".to_owned(), "/home/u".to_owned()),
            (key.to_owned(), exported.to_owned()),
            ("PATH".to_owned(), "/usr/bin".to_owned()),
        ]);
        let mut native = ambient.clone();
        if expected.is_none() {
            native.remove(key);
        }
        assert_eq!(login.env(&ambient), native, "{}: {exported}", login.key());
    }
}

#[test]
fn session_defaults_drop_exported_declared_homes() {
    for (provider, key) in [
        ("claude", "CLAUDE_CONFIG_DIR"),
        ("codex", "CODEX_HOME"),
        ("pi", "PI_CODING_AGENT_DIR"),
        ("grok", "GROK_HOME"),
    ] {
        let accounts = accounts(&format!("[{provider}.work]\nhome = '/srv/work'\n"));
        for stamp in [None, Some(name("default"))] {
            let login = session_login(&kind(provider), stamp.as_ref(), &accounts).unwrap();
            assert_default_login_env(&login, key);
        }
    }
}

#[test]
fn catalog_defaults_drop_exported_declared_homes() {
    for (provider, key) in [
        ("claude", "CLAUDE_CONFIG_DIR"),
        ("codex", "CODEX_HOME"),
        ("pi", "PI_CODING_AGENT_DIR"),
        ("grok", "GROK_HOME"),
    ] {
        let catalog = LoginCatalog::from_config_under(
            &accounts(&format!("[{provider}.work]\nhome = '/srv/work'\n")),
            Some(Path::new("/home/u")),
        )
        .unwrap();
        assert_default_login_env(
            &catalog.select(&kind(provider), &name("default")).unwrap(),
            key,
        );
        assert_default_login_env(
            catalog
                .all()
                .find(|login| login.kind() == &kind(provider) && login.is_default())
                .unwrap(),
            key,
        );
        let (other, other_key) = if provider == "claude" {
            ("codex", "CODEX_HOME")
        } else {
            ("claude", "CLAUDE_CONFIG_DIR")
        };
        let ambient = BTreeMap::from([(other_key.to_owned(), "/srv/work".to_owned())]);
        assert_eq!(
            catalog
                .select(&kind(other), &name("default"))
                .unwrap()
                .env(&ambient),
            ambient
        );
    }
}

#[test]
fn room_defaults_drop_exported_declared_homes() {
    let catalog = LoginCatalog::from_config_under(
        &accounts("[claude.work]\nhome = '/srv/work'\n"),
        Some(Path::new("/home/u")),
    )
    .unwrap();
    let set = RoomLoginSet::new(Some(Default::default()), Some(catalog), BTreeMap::new());
    assert_default_login_env(&set.default_login("claude").unwrap(), "CLAUDE_CONFIG_DIR");
}

#[test]
fn live_default_stamps_drop_exported_declared_homes() {
    let catalog = LoginCatalog::from_config_under(
        &accounts("[claude.work]\nhome = '/srv/work'\n"),
        Some(Path::new("/home/u")),
    )
    .unwrap();
    let mut set = RoomLoginSet::new(
        Some(RoomLogins::from([(kind("claude"), name("work"))]).into()),
        Some(catalog),
        BTreeMap::new(),
    );
    set.live_logins
        .insert(LoginKey::default_for(kind("claude")));
    let login = set
        .in_use("claude")
        .into_iter()
        .find(ProviderLogin::is_default)
        .unwrap();
    assert_default_login_env(&login, "CLAUDE_CONFIG_DIR");
}

#[test]
fn broken_declarations_leave_a_bare_session_default() {
    let accounts = accounts("[claude.work]\nhome = 'relative'\n");
    let ambient = BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), "/srv/work".to_owned())]);
    for stamp in [None, Some(name("default"))] {
        let login = session_login(&kind("claude"), stamp.as_ref(), &accounts).unwrap();
        assert!(login.is_default());
        assert_eq!(login.env(&ambient), ambient);
    }
}

#[test]
fn room_login_set_includes_only_defaults_and_live_root_stamps() {
    let catalog = LoginCatalog::from_config_under(
        &accounts("[claude.work]\nhome = \"/srv/work\"\n[claude.old]\nhome = \"/srv/old\"\n"),
        Some(Path::new("/home/u")),
    )
    .unwrap();
    let set = RoomLoginSet::new(
        Some(RoomLogins::new().into()),
        Some(catalog),
        BTreeMap::new(),
    );
    let mut root = super::super::AgentState::seed(
        kind("claude"),
        "root".into(),
        super::super::AgentStatus::Idle,
        jiff::Timestamp::UNIX_EPOCH,
    );
    root.login = Some(name("work"));
    let mut ended = root.clone();
    ended.login = Some(name("old"));
    ended.ended_at = Some(jiff::Timestamp::UNIX_EPOCH);
    let mut native_child = root.clone();
    native_child.login = Some(name("old"));
    native_child.parent_agent_id = Some("root".into());
    let set = set.with_agents(&[root.clone(), root, ended, native_child]);
    let keys: Vec<_> = set
        .in_use("claude")
        .iter()
        .map(|login| login.key().to_string())
        .collect();
    assert_eq!(keys, ["claude@default", "claude@work"]);
    assert!(
        set.keys_in_use()
            .contains(&LoginKey::new(kind("claude"), name("work")))
    );
    assert!(
        !set.keys_in_use()
            .contains(&LoginKey::new(kind("claude"), name("old")))
    );
    let reset = set.with_agents(&[]);
    assert_eq!(reset.in_use("claude").len(), 1);
    assert!(
        reset
            .keys_in_use()
            .contains(&LoginKey::new(kind("claude"), name("default")))
    );
}

#[test]
fn declared_answers_every_catalog_login_of_a_kind_and_none_without_a_catalog() {
    let catalog = LoginCatalog::from_config_under(
        &accounts("[codex.work]\nhome = \"/srv/work\"\n[claude.solo]\nhome = \"/srv/solo\"\n"),
        Some(Path::new("/home/u")),
    )
    .unwrap();
    let set = RoomLoginSet::new(
        Some(RoomLogins::from([(kind("codex"), name("work"))]).into()),
        Some(catalog),
        BTreeMap::new(),
    );
    let declared: Vec<_> = set
        .declared("codex")
        .iter()
        .map(|login| login.key().to_string())
        .collect();
    assert_eq!(declared, ["codex@default", "codex@work"]);
    let unloaded = RoomLoginSet::new(Some(RoomLogins::new().into()), None, BTreeMap::new());
    assert!(unloaded.declared("codex").is_empty());
}

#[test]
fn named_login_overrides_only_the_provider_home_key() {
    let ambient = BTreeMap::from([
        ("HOME".to_owned(), "/home/u".to_owned()),
        ("PATH".to_owned(), "/usr/bin".to_owned()),
    ]);
    for (kind_name, key) in [("claude", "CLAUDE_CONFIG_DIR"), ("codex", "CODEX_HOME")] {
        let login = ProviderLogin::named(kind(kind_name), name("work"), PathBuf::from("/srv/work"))
            .unwrap();
        let env = login.env(&ambient);
        assert_eq!(env.get(key).map(String::as_str), Some("/srv/work"));
        assert_eq!(env.get("PATH"), ambient.get("PATH"));
        assert_eq!(login.home_dir(&ambient), Some(PathBuf::from("/srv/work")));
        assert_eq!(login.key().to_string(), format!("{kind_name}@work"));

        let default = ProviderLogin::default_for(kind(kind_name));
        assert_eq!(default.env(&ambient), ambient);
        assert!(default.is_default());
        assert_eq!(
            default.home_dir(&ambient),
            Some(PathBuf::from(format!("/home/u/.{kind_name}")))
        );
    }
}

#[test]
fn session_login_env_resolves_named_accounts_and_refuses_an_undeclared_one() {
    let ambient = BTreeMap::from([("HOME".to_owned(), "/home/u".to_owned())]);
    let accounts = accounts("[claude.work]\nhome = \"/srv/work\"\n");
    let work = session_login(&kind("claude"), Some(&name("work")), &accounts)
        .expect("declared account")
        .env(&ambient);
    assert_eq!(
        work.get("CLAUDE_CONFIG_DIR").map(String::as_str),
        Some("/srv/work")
    );
    assert_eq!(work.get("HOME"), ambient.get("HOME"));
    assert!(matches!(
        session_login(&kind("claude"), Some(&name("missing")), &accounts),
        Err(RoomLoginErr::Login(LoginErr::Unknown { .. }))
    ));
    assert_eq!(
        session_login_env(&kind("claude"), None).expect("ambient"),
        ambient_env()
    );
}

#[test]
fn only_kinds_with_accounts_carry_a_named_login_and_none_is_named_default() {
    let named = |provider, account| {
        ProviderLogin::named(kind(provider), name(account), PathBuf::from("/srv/work"))
    };
    for provider in [
        "amp", "qwen", "copilot", "kiro", "qoder", "minimax", "deepseek", "kimi",
    ] {
        assert_eq!(
            named(provider, "work"),
            Err(LoginErr::Unsupported {
                kind: kind(provider)
            })
        );
    }
    for provider in ["claude", "codex", "pi", "antigravity", "grok"] {
        assert!(named(provider, "work").is_ok(), "{provider}");
        let reserved = named(provider, "default").unwrap_err().to_string();
        assert!(reserved.contains("is reserved"), "{reserved}");
    }
}

#[test]
fn catalog_carries_a_default_per_kind_and_every_declared_account() {
    let catalog = LoginCatalog::from_config_under(
        &accounts("[claude.work]\nhome = \"/srv/work\"\n[codex.personal]\n"),
        Some(Path::new("/home/u")),
    )
    .expect("catalog");

    let work = catalog.select(&kind("claude"), &name("work")).unwrap();
    assert_eq!(work.home(), Some(Path::new("/srv/work")));
    let personal = catalog.select(&kind("codex"), &name("personal")).unwrap();
    assert_eq!(
        personal.home(),
        Some(default_named_home(&kind("codex"), &name("personal")).as_path())
    );
    assert!(
        catalog
            .select(&kind("claude"), &LoginName::default_login())
            .unwrap()
            .is_default()
    );
    assert_eq!(
        catalog.select(&kind("claude"), &name("missing")),
        Err(LoginErr::Unknown {
            kind: kind("claude"),
            name: name("missing"),
            configured: vec![LoginName::default_login(), name("work")],
        })
    );
    assert_eq!(
        catalog.select(&kind("amp"), &name("work")),
        Err(LoginErr::Unsupported { kind: kind("amp") })
    );
}

#[test]
fn catalog_refuses_reserved_duplicate_relative_and_native_homes() {
    let native = LoginCatalog::from_config_under(
        &accounts("[claude.work]\nhome = \"/home/u/.claude\""),
        Some(Path::new("/home/u")),
    );
    assert!(matches!(native, Err(LoginConfigErr::NativeHome { .. })));

    let reserved = LoginCatalog::from_config_under(
        &accounts("[claude.default]\nhome = \"/srv/work\""),
        Some(Path::new("/home/u")),
    );
    assert!(matches!(reserved, Err(LoginConfigErr::ReservedName { .. })));

    let relative = LoginCatalog::from_config_under(
        &accounts("[codex.work]\nhome = \"relative/home\""),
        Some(Path::new("/home/u")),
    );
    assert!(matches!(relative, Err(LoginConfigErr::RelativeHome { .. })));

    for toml in ["[claude.work]\nhome = \"/srv/a,b\"", "[claude.projects]\n"] {
        let ambiguous =
            LoginCatalog::from_config_under(&accounts(toml), Some(Path::new("/home/u")));
        assert!(matches!(
            ambiguous,
            Err(LoginConfigErr::AmbiguousHome { .. })
        ));
    }

    let duplicate = LoginCatalog::from_config_under(
        &accounts("[claude.a]\nhome = \"/srv/work\"\n[claude.b]\nhome = \"/srv/./work\""),
        Some(Path::new("/home/u")),
    );
    assert!(matches!(
        duplicate,
        Err(LoginConfigErr::DuplicateHome { name, first, .. }) if name.as_str() == "b" && first.as_str() == "a"
    ));
}

#[test]
fn a_declared_tilde_expands_from_the_callers_home() {
    let actual = [
        ("~/.claude-work", Some("/home/u")),
        ("~", Some("/srv/u")),
        ("/srv/work", Some("/home/u")),
        ("~/.claude-work", None),
    ]
    .map(|(declared, home)| {
        LoginCatalog::from_config_under(
            &accounts(&format!("[claude.work]\nhome = '{declared}'\n")),
            home.map(Path::new),
        )
        .map(|catalog| {
            catalog
                .select(&kind("claude"), &name("work"))
                .unwrap()
                .home()
                .unwrap()
                .to_owned()
        })
    });
    assert_eq!(
        actual,
        [
            Ok(PathBuf::from("/home/u/.claude-work")),
            Ok(PathBuf::from("/srv/u")),
            Ok(PathBuf::from("/srv/work")),
            Err(LoginConfigErr::RelativeHome {
                kind: kind("claude"),
                name: name("work"),
                home: PathBuf::from("~/.claude-work"),
            }),
        ]
    );
}

#[test]
fn a_kind_with_a_broken_declaration_answers_every_selection_with_that_error() {
    let (catalog, errors) = LoginCatalog::room_view(&accounts(
        "[claude.bad]\nhome = \"relative\"\n[codex.work]\n",
    ));
    let broken = errors[&kind("claude")].to_string();
    for account in ["default", "bad", "work"] {
        let (claude, account) = (kind("claude"), name(account));
        assert_eq!(
            catalog.select(&claude, &account).unwrap_err().to_string(),
            broken
        );
        assert_eq!(
            catalog
                .select_machine(&claude, &account)
                .unwrap_err()
                .to_string(),
            broken
        );
    }
    assert!(catalog.select(&kind("codex"), &name("work")).is_ok());
}

#[test]
fn room_selection_names_one_login_per_kind() {
    let config = accounts("[claude.work]\nhome = \"/srv/work\"");
    let selection: RoomAccounts = RoomLogins::from([(kind("claude"), name("work"))]).into();

    let room: Vec<_> = crate::agents::known_kinds()
        .map(|kind_name| selection.login(&kind(kind_name), &config).unwrap())
        .collect();
    assert_eq!(room.len(), crate::agents::known_kinds().count());
    let claude = room
        .iter()
        .find(|login| login.kind() == &kind("claude"))
        .unwrap();
    assert_eq!(claude.home(), Some(Path::new("/srv/work")));
    assert!(
        room.iter()
            .filter(|login| login.kind() != &kind("claude"))
            .all(ProviderLogin::is_default)
    );

    assert_eq!(
        selection.login(&kind("claude"), &config).unwrap(),
        claude.clone()
    );
    assert!(
        selection
            .login(&kind("codex"), &config)
            .unwrap()
            .is_default()
    );
}

#[test]
fn a_named_account_preflights_its_home_and_hooks() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("work");
    let ambient = BTreeMap::from([(
        "HOME".to_owned(),
        temp.path().join("u").to_string_lossy().into_owned(),
    )]);
    let login = ProviderLogin::named(kind("claude"), name("work"), home.clone()).unwrap();

    assert!(matches!(
        login.preflight(&ambient),
        Err(BirthLoginErr::MissingHome { .. })
    ));
    std::fs::create_dir_all(&home).unwrap();
    let missing = login.preflight(&ambient).unwrap_err();
    assert!(matches!(missing, BirthLoginErr::HooksMissing { .. }));
    assert!(
        missing
            .to_string()
            .ends_with("run `rimz accounts add claude work`")
    );

    crate::agents::find_definition("claude")
        .unwrap()
        .install_hooks(&login.env(&ambient), Default::default())
        .unwrap();
    assert_eq!(login.preflight(&ambient), Ok(()));
    assert_eq!(
        ProviderLogin::default_for(kind("claude")).preflight(&ambient),
        Ok(())
    );
}

#[test]
fn a_shared_account_without_hooks_names_the_home_they_are_read_from() {
    let temp = tempfile::tempdir().unwrap();
    let user = temp.path().join("u");
    let home = temp.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    let catalog = LoginCatalog::from_config_under(
        &accounts(&format!("[antigravity.work]\nhome = {home:?}\n")),
        Some(&user),
    )
    .unwrap();
    let work = catalog.select(&kind("antigravity"), &name("work")).unwrap();
    let ambient = BTreeMap::from([("HOME".to_owned(), user.to_string_lossy().into_owned())]);
    assert_eq!(
        work.preflight(&ambient),
        Err(BirthLoginErr::HooksMissing {
            kind: kind("antigravity"),
            name: name("work"),
            home: user.join(".gemini/antigravity-cli"),
        })
    );
}

#[test]
fn deciding_machine_selection_refuses_unknown_names_and_unsupported_kinds() {
    let catalog =
        LoginCatalog::from_config_under(&AccountsConfig::default(), Some(Path::new("/home/u")))
            .unwrap();
    for provider in ["codex", "kimi"] {
        let error = catalog
            .select_machine(&kind(provider), &name("missing"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("[accounts.use]"), "{error}");
        assert_eq!(
            error
                .matches(&format!("rimz accounts add {provider} missing"))
                .count(),
            usize::from(provider == "codex"),
            "{error}"
        );
        assert!(
            error.contains(&format!("rimz accounts use --global {provider} default")),
            "{error}"
        );
        assert!(
            error.contains(
                &crate::config::MachineConfig::config_path()
                    .display()
                    .to_string()
            ),
            "{error}"
        );
    }
}

#[test]
fn room_accounts_take_pin_then_project_then_machine_then_provider() {
    fn logins(pairs: &[(&str, &str)]) -> RoomLogins {
        pairs.iter().map(|(k, n)| (kind(k), name(n))).collect()
    }
    let resolve = |pins: &[(&str, &str)], project: &[(&str, &str)], machine: &[(&str, &str)]| {
        let mut config = crate::config::MachineConfig {
            accounts: accounts(
                "[claude.work]\nhome = \"/srv/claude-work\"\n[claude.personal]\nhome = \"/srv/claude-personal\"\n[codex.work]\nhome = \"/srv/codex-work\"\n",
            ),
            ..Default::default()
        };
        config.accounts.use_accounts = logins(machine);
        RoomAccounts::from_layers(
            &logins(pins),
            crate::trust::ProjectLogins::from_applied(logins(project)),
            &config,
        )
    };
    let account = |accounts: &RoomAccounts, provider: &str| {
        let account = accounts.account(&kind(provider)).unwrap();
        (account.name, account.source)
    };
    let expect = |login: &str, source: LoginSource| (name(login), source);

    let layered = resolve(
        &[("claude", "work")],
        &[("claude", "personal"), ("codex", "work")],
        &[],
    );
    assert_eq!(
        account(&layered, "claude"),
        expect("work", LoginSource::Pinned)
    );
    assert_eq!(
        account(&layered, "codex"),
        expect("work", LoginSource::Project)
    );
    assert_eq!(
        account(&layered, "pi"),
        expect("default", LoginSource::Provider)
    );

    let bare = resolve(&[], &[], &[]);
    for provider in ["claude", "codex", "pi"] {
        assert_eq!(
            account(&bare, provider),
            expect("default", LoginSource::Provider)
        );
    }

    let unknown = resolve(&[], &[("claude", "travel")], &[]);
    let Err(RoomLoginErr::Resolution(inner)) = unknown.account(&kind("claude")) else {
        panic!("an undeclared project account must refuse");
    };
    assert!(
        matches!(
            inner.as_ref(),
            RoomLoginErr::Login(LoginErr::Unknown { .. })
        ),
        "{inner:?}"
    );
    assert_eq!(
        account(&unknown, "codex"),
        expect("default", LoginSource::Provider)
    );

    let escape = resolve(&[("claude", "default")], &[("claude", "travel")], &[]);
    assert_eq!(
        account(&escape, "claude"),
        expect("default", LoginSource::Pinned)
    );

    let machine = resolve(&[], &[], &[("claude", "work"), ("codex", "work")]);
    for provider in ["claude", "codex"] {
        assert_eq!(
            account(&machine, provider),
            expect("work", LoginSource::Machine)
        );
    }

    let overridden = resolve(
        &[("claude", "default")],
        &[("codex", "default")],
        &[("claude", "work"), ("codex", "work")],
    );
    assert_eq!(
        account(&overridden, "claude"),
        expect("default", LoginSource::Pinned)
    );
    assert_eq!(
        account(&overridden, "codex"),
        expect("default", LoginSource::Project)
    );

    let pinned = resolve(&[("codex", "default")], &[], &[("codex", "missing")]);
    assert_eq!(
        account(&pinned, "codex"),
        expect("default", LoginSource::Pinned)
    );
    let project = resolve(&[], &[("codex", "default")], &[("codex", "missing")]);
    assert_eq!(
        account(&project, "codex"),
        expect("default", LoginSource::Project)
    );
    let dangling = resolve(&[], &[], &[("codex", "missing")])
        .account(&kind("codex"))
        .unwrap_err()
        .to_string();
    assert!(dangling.contains("[accounts.use]"), "{dangling}");
}

#[test]
fn room_login_set_answers_the_room_account_and_nothing_it_cannot_resolve() {
    let catalog = LoginCatalog::from_config_under(
        &accounts("[claude.work]\nhome = \"/srv/work\"\n"),
        Some(Path::new("/home/u")),
    )
    .expect("catalog");
    let ambient = BTreeMap::from([("HOME".to_owned(), "/home/u".to_owned())]);
    let set = RoomLoginSet::new(
        Some(RoomLogins::from([(kind("claude"), name("work"))]).into()),
        Some(catalog.clone()),
        ambient.clone(),
    );

    let claude = set.default_login("claude").expect("claude login");
    assert_eq!(claude.key().to_string(), "claude@work");
    assert_eq!(
        set.env(&claude)
            .get("CLAUDE_CONFIG_DIR")
            .map(String::as_str),
        Some("/srv/work")
    );
    assert_eq!(
        set.default_key("codex").map(|key| key.to_string()),
        Some("codex@default".to_owned())
    );

    let removed = RoomLoginSet::new(
        Some(RoomLogins::from([(kind("claude"), name("gone"))]).into()),
        Some(catalog),
        ambient.clone(),
    );
    assert_eq!(removed.default_login("claude"), None);
    assert!(
        removed
            .default_login("codex")
            .is_some_and(|login| login.is_default())
    );

    let unreadable = RoomLoginSet::new(None, None, ambient);
    assert_eq!(unreadable.default_login("codex"), None);
}

#[test]
fn room_login_set_reads_default_under_the_native_home() {
    let catalog = LoginCatalog::from_config_under(
        &accounts("[claude.work]\nhome = \"/srv/work\"\n"),
        Some(Path::new("/home/u")),
    )
    .expect("catalog");
    let default = ProviderLogin::default_for(kind("claude"));
    let work = catalog.select(&kind("claude"), &name("work")).unwrap();
    for (exported, with_catalog, expected) in [
        ("/srv/work", true, None),
        ("/srv/elsewhere", true, Some("/srv/elsewhere")),
        ("/srv/work", false, Some("/srv/work")),
    ] {
        let ambient = BTreeMap::from([
            ("HOME".to_owned(), "/home/u".to_owned()),
            ("CLAUDE_CONFIG_DIR".to_owned(), exported.to_owned()),
        ]);
        let set = RoomLoginSet::new(
            Some(Default::default()),
            with_catalog.then(|| catalog.clone()),
            ambient,
        );
        let env = set.env(&default);
        assert_eq!(env.get("CLAUDE_CONFIG_DIR").map(String::as_str), expected);
        assert_eq!(
            default.home_dir(&env),
            Some(PathBuf::from(expected.unwrap_or("/home/u/.claude")))
        );
        assert_eq!(
            set.env(&work).get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some("/srv/work")
        );
    }
}

#[test]
fn exported_provider_home_naming_an_account_is_refused() {
    let catalog = LoginCatalog::from_config_under(
        &accounts("[codex.rimio]\nhome = \"/srv/rimio\"\n[claude.work]\nhome = \"/srv/work\""),
        Some(Path::new("/home/u")),
    )
    .expect("catalog");
    let rimio = catalog.select(&kind("codex"), &name("rimio")).unwrap();
    let work = catalog.select(&kind("claude"), &name("work")).unwrap();
    let ambient = |key: &str, value: &str| {
        BTreeMap::from([
            ("HOME".to_owned(), "/home/u".to_owned()),
            (key.to_owned(), value.to_owned()),
        ])
    };

    assert!(matches!(
        rimio.check_exported_home(&ambient("CODEX_HOME", "/srv/./rimio/")),
        Err(LoginConfigErr::ExportedHome {
            env_key: "CODEX_HOME",
            ..
        })
    ));
    assert!(matches!(
        work.check_exported_home(&ambient("CLAUDE_CONFIG_DIR", "/srv/work")),
        Err(LoginConfigErr::ExportedHome {
            env_key: "CLAUDE_CONFIG_DIR",
            ..
        })
    ));
    let message = rimio
        .check_exported_home(&ambient("CODEX_HOME", "/srv/rimio"))
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("rimz accounts use --global codex rimio"),
        "{message}"
    );

    assert_eq!(
        rimio.check_exported_home(&ambient("CODEX_HOME", "/srv/other")),
        Ok(())
    );
    assert_eq!(
        rimio.check_exported_home(&ambient("CODEX_HOME", "")),
        Ok(())
    );
    assert_eq!(
        rimio.check_exported_home(&ambient("CLAUDE_CONFIG_DIR", "/srv/rimio")),
        Ok(())
    );
    let default = catalog
        .select(&kind("codex"), &LoginName::default_login())
        .unwrap();
    assert_eq!(
        default.check_exported_home(&ambient("CODEX_HOME", "/srv/rimio")),
        Ok(())
    );
}

#[test]
fn default_health_checks_the_provider_home_and_names_the_hooks_fix() {
    let temp = tempfile::tempdir().unwrap();
    let user = temp.path().join("u");
    let ambient = BTreeMap::from([("HOME".to_owned(), user.to_string_lossy().into_owned())]);
    let default = ProviderLogin::default_for(kind("claude"));

    let missing = default.health(&ambient).unwrap_err();
    assert_eq!(
        AccountStatus::of(Some(&missing)),
        AccountStatus::HomeMissing
    );
    assert!(
        missing
            .to_string()
            .ends_with("run `rimz hooks install claude`"),
        "{missing}"
    );
    std::fs::create_dir_all(user.join(".claude")).unwrap();
    let unhooked = default.health(&ambient).unwrap_err();
    assert_eq!(AccountStatus::of(Some(&unhooked)).as_str(), "hooks missing");
    assert!(
        unhooked
            .to_string()
            .ends_with("run `rimz hooks install claude`"),
        "{unhooked}"
    );
    assert_eq!(default.preflight(&ambient), Ok(()));

    crate::agents::find_definition("claude")
        .unwrap()
        .install_hooks(&ambient, Default::default())
        .unwrap();
    assert_eq!(default.health(&ambient), Ok(()));
    assert_eq!(AccountStatus::of(None).as_str(), "ready");
    assert_eq!(AccountStatus::LoggedOut.as_str(), "logged out");
    assert_eq!(
        serde_json::to_value(AccountStatus::LoggedOut).unwrap(),
        "logged_out"
    );
    assert_eq!(
        serde_json::to_value(AccountStatus::HooksUntrusted).unwrap(),
        "hooks_untrusted"
    );
}

#[test]
fn deepseek_default_health_checks_home_and_plugin_install() {
    let temp = tempfile::tempdir().unwrap();
    let user = temp.path().join("u");
    let ambient = BTreeMap::from([
        ("HOME".to_owned(), user.to_string_lossy().into_owned()),
        ("PATH".to_owned(), String::new()),
    ]);
    let default = ProviderLogin::default_for(kind("deepseek"));

    let missing = default.health(&ambient).unwrap_err();
    assert_eq!(
        AccountStatus::of(Some(&missing)),
        AccountStatus::HomeMissing
    );
    assert!(
        missing
            .to_string()
            .ends_with("run `rimz hooks install deepseek`"),
        "{missing}"
    );

    std::fs::create_dir_all(user.join(".dsh")).unwrap();
    let unhooked = default.health(&ambient).unwrap_err();
    assert_eq!(AccountStatus::of(Some(&unhooked)).as_str(), "hooks missing");

    let adapter = crate::agents::find_definition("deepseek").unwrap();
    assert!(matches!(
        crate::agents::preflight_hooks(
            adapter,
            &ambient,
            crate::agents::TurnLifecycleNeed::Required
        ),
        Err(crate::agents::HookPreflightErr::HooksMissing)
    ));
    adapter.install_hooks(&ambient, Default::default()).unwrap();
    assert_eq!(default.health(&ambient), Ok(()));
    assert!(
        crate::agents::preflight_hooks(
            adapter,
            &ambient,
            crate::agents::TurnLifecycleNeed::Required
        )
        .is_ok()
    );

    let absent = temp.path().join("absent");
    for (home_dir, bad, label) in [
        (&user, "relative/dsh".to_owned(), "installed relative"),
        (&user, "/".to_owned(), "installed root"),
        (
            &user,
            user.to_string_lossy().into_owned(),
            "installed eq HOME",
        ),
        (
            &user,
            temp.path().to_string_lossy().into_owned(),
            "installed ancestor",
        ),
        (&absent, "relative/dsh".to_owned(), "absent relative"),
        (&absent, "/".to_owned(), "absent root"),
        (
            &absent,
            absent.to_string_lossy().into_owned(),
            "absent eq HOME",
        ),
        (
            &absent,
            temp.path().to_string_lossy().into_owned(),
            "absent ancestor",
        ),
    ] {
        let env = BTreeMap::from([
            ("HOME".to_owned(), home_dir.to_string_lossy().into_owned()),
            ("DSH_HOME".to_owned(), bad.clone()),
            ("PATH".to_owned(), String::new()),
        ]);
        assert!(
            matches!(
                default.health(&env),
                Err(BirthLoginErr::HooksDisabled { .. })
            ),
            "{label}: expected HooksDisabled for DSH_HOME={bad}"
        );
    }
    let no_home = BTreeMap::from([
        ("DSH_HOME".to_owned(), "relative/dsh".to_owned()),
        ("PATH".to_owned(), String::new()),
    ]);
    assert!(matches!(
        default.health(&no_home),
        Err(BirthLoginErr::HooksDisabled { .. })
    ));
}

#[test]
fn native_ambient_drops_only_an_exported_home_naming_a_declared_account() {
    let catalog = LoginCatalog::from_config_under(
        &accounts("[codex.team]\nhome = \"/srv/team\"\n"),
        Some(Path::new("/home/u")),
    )
    .expect("catalog");
    let ambient = |value: &str| {
        BTreeMap::from([
            ("HOME".to_owned(), "/home/u".to_owned()),
            ("CODEX_HOME".to_owned(), value.to_owned()),
        ])
    };
    let default = ProviderLogin::default_for(kind("codex"));

    let native = catalog.native_ambient(&kind("codex"), &ambient("/srv/team"));
    assert_eq!(native.get("CODEX_HOME"), None);
    assert_eq!(
        default.home_dir(&native),
        Some(PathBuf::from("/home/u/.codex"))
    );
    let elsewhere = ambient("/srv/elsewhere");
    assert_eq!(
        catalog.native_ambient(&kind("codex"), &elsewhere),
        elsewhere
    );
    let team = ambient("/srv/team");
    assert_eq!(catalog.native_ambient(&kind("claude"), &team), team);
}

#[test]
fn pool_joins_default_and_shared_accounts_and_isolates_the_rest() {
    let catalog = LoginCatalog::from_config_under(
        &accounts(
            "[claude.work]\nhome = \"/srv/work\"\n[claude.personal]\nhome = \"/srv/personal\"\nhistory = \"shared\"\n[claude.solo]\nhome = \"/srv/solo\"\nhistory = \"standalone\"\n",
        ),
        Some(Path::new("/home/u")),
    )
    .expect("catalog");
    let key = |kind_name: &str, login: &str| LoginKey::new(kind(kind_name), name(login));
    for shared in ["default", "work", "personal"] {
        assert_eq!(
            catalog.pool(&key("claude", shared)),
            LoginKey::default_for(kind("claude")),
            "{shared}"
        );
    }
    assert_eq!(catalog.pool(&key("claude", "solo")), key("claude", "solo"));
    assert_eq!(catalog.pool(&key("claude", "gone")), key("claude", "gone"));
    assert_eq!(catalog.pool(&key("codex", "work")), key("codex", "work"));
    assert_eq!(
        catalog.pool(&key("codex", "default")),
        LoginKey::default_for(kind("codex"))
    );
    for login in catalog.all() {
        assert_eq!(login.pool(), catalog.pool(&login.key()), "{}", login.key());
    }
    let room = RoomLoginSet::new(None, Some(catalog), BTreeMap::new());
    assert_eq!(
        room.pool(&key("claude", "work")),
        LoginKey::default_for(kind("claude"))
    );
    assert_eq!(room.pool(&key("claude", "solo")), key("claude", "solo"));
    let unloaded = LoginCatalog::default();
    assert_eq!(unloaded.pool(&key("claude", "work")), key("claude", "work"));
    let unloaded = RoomLoginSet::new(None, None, BTreeMap::new());
    assert_eq!(unloaded.pool(&key("claude", "work")), key("claude", "work"));
}

#[test]
fn a_shared_codex_login_points_its_databases_at_the_default_home() {
    let catalog = LoginCatalog::from_config_under(
        &accounts(
            "[codex.work]\nhome = \"/srv/work\"\n[codex.solo]\nhome = \"/srv/solo\"\nhistory = \"standalone\"\n[claude.work]\nhome = \"/srv/claude\"\n",
        ),
        Some(Path::new("/home/u")),
    )
    .expect("catalog");
    let ambient = BTreeMap::from([("HOME".to_owned(), "/home/u".to_owned())]);
    let with = |key: &str, value: &str| {
        let mut env = ambient.clone();
        env.insert(key.to_owned(), value.to_owned());
        env
    };
    let work = catalog.select(&kind("codex"), &name("work")).unwrap();
    let solo = catalog.select(&kind("codex"), &name("solo")).unwrap();
    let claude = catalog.select(&kind("claude"), &name("work")).unwrap();
    assert!(work.shares_history());
    assert!(claude.shares_history());
    assert!(!solo.shares_history());
    assert!(!ProviderLogin::default_for(kind("codex")).shares_history());

    let databases = |env: BTreeMap<String, String>| env.get("CODEX_SQLITE_HOME").cloned();
    assert_eq!(
        work.overrides(&ambient),
        BTreeMap::from([
            ("CODEX_HOME".to_owned(), "/srv/work".to_owned()),
            ("CODEX_SQLITE_HOME".to_owned(), "/home/u/.codex".to_owned()),
        ])
    );
    for exported in ["/srv/work", "/srv/solo"] {
        let pane = with("CODEX_HOME", exported);
        assert_eq!(
            work.default_home(&pane),
            Some(PathBuf::from("/home/u/.codex"))
        );
        assert_eq!(
            databases(work.env(&pane)).as_deref(),
            Some("/home/u/.codex")
        );
    }
    assert_eq!(
        databases(work.env(&with("CODEX_HOME", "/data/codex"))).as_deref(),
        Some("/data/codex")
    );
    assert_eq!(
        databases(work.env(&with("CODEX_SQLITE_HOME", "/data/db"))).as_deref(),
        Some("/data/db")
    );
    assert_eq!(databases(solo.env(&ambient)), None);
    assert_eq!(databases(claude.env(&ambient)), None);
    assert_eq!(
        databases(ProviderLogin::default_for(kind("codex")).env(&ambient)),
        None
    );
}

#[test]
fn an_antigravity_account_shares_history_by_default_and_isolates_standalone() {
    let accounts: AccountsConfig = toml::from_str(
        "[antigravity.work]\nhome = \"/srv/work\"\n\
         [antigravity.shared]\nhome = \"/srv/shared\"\nhistory = \"shared\"\n\
         [antigravity.solo]\nhome = \"/srv/solo\"\nhistory = \"standalone\"\n",
    )
    .unwrap();
    let catalog = LoginCatalog::from_config_under(&accounts, Some(Path::new("/home/me"))).unwrap();
    let ambient = BTreeMap::from([("HOME".to_owned(), "/home/me".to_owned())]);
    let default = catalog
        .select(&kind("antigravity"), &LoginName::default_login())
        .unwrap();
    let work = catalog.select(&kind("antigravity"), &name("work")).unwrap();
    let shared = catalog
        .select(&kind("antigravity"), &name("shared"))
        .unwrap();
    let solo = catalog.select(&kind("antigravity"), &name("solo")).unwrap();

    for login in [&work, &shared] {
        assert!(login.shares_history(), "{}", login.key());
        assert_eq!(login.pool(), LoginKey::default_for(kind("antigravity")));
        assert_eq!(
            catalog.pool(&login.key()),
            LoginKey::default_for(kind("antigravity"))
        );
        assert_eq!(
            login.overrides(&ambient),
            BTreeMap::from([(
                "RIMZ_ANTIGRAVITY_LOGIN_HOME".to_owned(),
                login.home().unwrap().display().to_string(),
            )])
        );
        assert_eq!(
            login.home.as_ref().map(|home| home.env_key),
            Some("RIMZ_ANTIGRAVITY_LOGIN_HOME")
        );
        assert!(
            !login.env(&ambient).contains_key("RIMZ_ANTIGRAVITY_HOME"),
            "{:?}",
            login.env(&ambient)
        );
    }

    assert!(!solo.shares_history());
    assert_eq!(solo.pool(), solo.key());
    assert_eq!(catalog.pool(&solo.key()), solo.key());
    assert_eq!(
        solo.overrides(&ambient),
        BTreeMap::from([("RIMZ_ANTIGRAVITY_HOME".to_owned(), "/srv/solo".to_owned())])
    );
    assert!(
        !solo
            .env(&ambient)
            .contains_key("RIMZ_ANTIGRAVITY_LOGIN_HOME"),
        "{:?}",
        solo.env(&ambient)
    );

    let shared_pane = BTreeMap::from([
        ("HOME".to_owned(), "/home/me".to_owned()),
        (
            "RIMZ_ANTIGRAVITY_LOGIN_HOME".to_owned(),
            "/srv/work".to_owned(),
        ),
    ]);
    assert!(
        !default
            .env(&shared_pane)
            .contains_key("RIMZ_ANTIGRAVITY_LOGIN_HOME")
    );
    assert!(
        !solo
            .env(&shared_pane)
            .contains_key("RIMZ_ANTIGRAVITY_LOGIN_HOME")
    );
    assert!(matches!(
        work.check_exported_home(&shared_pane),
        Err(LoginConfigErr::ExportedHome {
            env_key: "RIMZ_ANTIGRAVITY_LOGIN_HOME",
            ..
        })
    ));

    let standalone_pane = BTreeMap::from([
        ("HOME".to_owned(), "/home/me".to_owned()),
        ("RIMZ_ANTIGRAVITY_HOME".to_owned(), "/srv/solo".to_owned()),
    ]);
    assert!(
        !work
            .env(&standalone_pane)
            .contains_key("RIMZ_ANTIGRAVITY_HOME")
    );
    assert_eq!(
        work.env(&standalone_pane)
            .get("RIMZ_ANTIGRAVITY_LOGIN_HOME")
            .map(String::as_str),
        Some("/srv/work")
    );

    let undeclared = BTreeMap::from([
        ("HOME".to_owned(), "/home/me".to_owned()),
        (
            "RIMZ_ANTIGRAVITY_LOGIN_HOME".to_owned(),
            "/srv/elsewhere".to_owned(),
        ),
    ]);
    assert_eq!(
        default
            .env(&undeclared)
            .get("RIMZ_ANTIGRAVITY_LOGIN_HOME")
            .map(String::as_str),
        Some("/srv/elsewhere")
    );

    let stale_standalone = BTreeMap::from([
        ("HOME".to_owned(), "/home/me".to_owned()),
        (
            "RIMZ_ANTIGRAVITY_HOME".to_owned(),
            "/srv/removed-solo".to_owned(),
        ),
    ]);
    assert_eq!(
        default
            .env(&stale_standalone)
            .get("RIMZ_ANTIGRAVITY_HOME")
            .map(String::as_str),
        Some("/srv/removed-solo")
    );
    assert!(
        !work
            .env(&stale_standalone)
            .contains_key("RIMZ_ANTIGRAVITY_HOME"),
        "{:?}",
        work.env(&stale_standalone)
    );
    assert_eq!(
        work.env(&stale_standalone)
            .get("RIMZ_ANTIGRAVITY_LOGIN_HOME")
            .map(String::as_str),
        Some("/srv/work")
    );

    assert!(
        !solo
            .env(&undeclared)
            .contains_key("RIMZ_ANTIGRAVITY_LOGIN_HOME"),
        "{:?}",
        solo.env(&undeclared)
    );
    assert_eq!(
        solo.env(&undeclared)
            .get("RIMZ_ANTIGRAVITY_HOME")
            .map(String::as_str),
        Some("/srv/solo")
    );
}

#[test]
fn a_named_grok_account_stays_standalone_and_drops_ambient_grok_auth_path() {
    let config = accounts(
        "[grok.work]\nhome = \"/srv/grok-work\"\n[grok.shared_cfg]\nhome = \"/srv/grok-shared\"\nhistory = \"shared\"\n[grok.solo]\nhome = \"/srv/grok-solo\"\nhistory = \"standalone\"\n",
    );
    let catalog = LoginCatalog::from_config_under(&config, Some(Path::new("/home/me"))).unwrap();
    let default = catalog.select(&kind("grok"), &name("default")).unwrap();
    for account_name in ["work", "shared_cfg", "solo"] {
        let login = catalog.select(&kind("grok"), &name(account_name)).unwrap();
        assert!(
            !login.shares_history(),
            "{account_name} must stay standalone"
        );
        assert_eq!(login.pool(), login.key(), "{account_name}");
        assert_eq!(catalog.pool(&login.key()), login.key(), "{account_name}");
    }

    let work = catalog.select(&kind("grok"), &name("work")).unwrap();
    let ambient = BTreeMap::from([
        ("HOME".to_owned(), "/home/me".to_owned()),
        (
            "GROK_AUTH_PATH".to_owned(),
            "/srv/other/auth.json".to_owned(),
        ),
        ("XAI_API_KEY".to_owned(), "shared-api-key".to_owned()),
        (
            "GROK_CODE_XAI_API_KEY".to_owned(),
            "shared-code-key".to_owned(),
        ),
    ]);
    let named_env = work.env(&ambient);
    assert_eq!(
        named_env.get("GROK_HOME").map(String::as_str),
        Some("/srv/grok-work")
    );
    assert!(
        !named_env.contains_key("GROK_AUTH_PATH"),
        "named grok login must drop ambient GROK_AUTH_PATH: {named_env:?}"
    );
    assert_eq!(
        named_env.get("XAI_API_KEY").map(String::as_str),
        Some("shared-api-key")
    );
    assert_eq!(
        named_env.get("GROK_CODE_XAI_API_KEY").map(String::as_str),
        Some("shared-code-key")
    );

    let default_env = default.env(&ambient);
    assert_eq!(
        default_env.get("GROK_AUTH_PATH").map(String::as_str),
        Some("/srv/other/auth.json")
    );
}

#[test]
fn birth_login_err_repair_omits_started_as_for_hooks_untrusted() {
    let untrusted = BirthLoginErr::HooksUntrusted {
        kind: kind("codex"),
        name: name("work"),
        home: Box::new(PathBuf::from("/srv/work")),
        env_key: Some("CODEX_HOME"),
        hooks: "rimz".into(),
        fix: "open codex and trust the hooks".into(),
        choice: Some("Trust"),
    };
    assert_eq!(
        untrusted.to_string(),
        "RimZ hooks for codex account `work` at `/srv/work` are untrusted (rimz); open codex and trust the hooks, started as `CODEX_HOME=/srv/work codex`",
    );
    assert_eq!(untrusted.repair(), "open codex and trust the hooks");

    let missing_home = BirthLoginErr::MissingHome {
        kind: kind("codex"),
        name: name("work"),
        home: PathBuf::from("/srv/work"),
    };
    assert_eq!(missing_home.repair(), "run rimz accounts add codex work");

    let hooks_missing_default = BirthLoginErr::HooksMissing {
        kind: kind("codex"),
        name: LoginName::default_login(),
        home: PathBuf::from("/home/u/.codex"),
    };
    assert_eq!(
        hooks_missing_default.repair(),
        "run rimz hooks install codex"
    );

    let hooks_disabled = BirthLoginErr::HooksDisabled {
        kind: kind("antigravity"),
        name: name("work"),
        reason: "plugin disabled".into(),
        fix: "run `agy plugin enable rimz`".into(),
    };
    assert_eq!(hooks_disabled.repair(), "run `agy plugin enable rimz`");

    let login = BirthLoginErr::Login(LoginErr::Unsupported { kind: kind("kimi") });
    assert_eq!(login.repair(), login.to_string());
}

#[test]
fn room_accounts_non_room_account_treats_unconfirmable_default_as_non_room() {
    let default = ProviderLogin::default_for(kind("codex"));
    let work = ProviderLogin::named(kind("codex"), name("work"), PathBuf::from("/srv/work"))
        .expect("codex supports named logins");

    let pinned_work = RoomAccounts::from(RoomLogins::from([(kind("codex"), name("work"))]));
    assert_eq!(pinned_work.non_room_account(&work), None);
    assert_eq!(pinned_work.non_room_account(&default), Some(default.name()));

    let unavailable = RoomAccounts::unavailable(RoomLoginErr::Login(LoginErr::Unsupported {
        kind: kind("codex"),
    }));
    assert_eq!(unavailable.non_room_account(&work), Some(work.name()));
    assert_eq!(unavailable.non_room_account(&default), Some(default.name()));
}

#[test]
fn named_codex_login_drops_ambient_config_override() {
    let ambient = BTreeMap::from([
        ("HOME".to_owned(), "/home/me".to_owned()),
        (
            "RIMZ_CODEX_CONFIG".to_owned(),
            "/srv/other/config.toml".to_owned(),
        ),
    ]);
    let work = ProviderLogin::named(kind("codex"), name("work"), PathBuf::from("/srv/work"))
        .expect("codex supports named logins");
    let named_env = work.env(&ambient);
    assert_eq!(
        named_env.get("CODEX_HOME").map(String::as_str),
        Some("/srv/work")
    );
    assert!(!named_env.contains_key("RIMZ_CODEX_CONFIG"));
    let codex = crate::agents::find_definition("codex").expect("codex adapter");
    assert_eq!(
        codex.model_config_path(&named_env),
        Some(PathBuf::from("/srv/work/config.toml"))
    );

    let default = ProviderLogin::default_for(kind("codex"));
    let default_env = default.env(&ambient);
    assert_eq!(
        default_env.get("RIMZ_CODEX_CONFIG").map(String::as_str),
        Some("/srv/other/config.toml")
    );
    assert_eq!(
        codex.model_config_path(&default_env),
        Some(PathBuf::from("/srv/other/config.toml"))
    );
}
