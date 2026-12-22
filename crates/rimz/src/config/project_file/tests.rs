use super::*;

fn notices(text: &str) -> Vec<(String, String)> {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".rimz")).unwrap();
    std::fs::write(root.path().join(".rimz/config.toml"), text).unwrap();
    project_key_notices(root.path())
        .into_iter()
        .map(|notice| (notice.key().to_owned(), notice.to_string()))
        .collect()
}

fn unknown(key: &str) -> (String, String) {
    (
        key.to_owned(),
        format!("project config ignores unknown key `{key}`; remove or rename it"),
    )
}

fn pointer() -> (String, String) {
    (
        "agents.profiles".to_owned(),
        "project config ignores `agents.profiles`, which is not a project table; \
         declare repository profiles as `.rimz/agents/<name>.md`"
            .to_owned(),
    )
}

fn machine_only(key: &str) -> (String, String) {
    (
        key.to_owned(),
        format!("project config ignores machine-only key `{key}`; set it in ~/.rimz/config.toml"),
    )
}

#[test]
fn a_machine_spelled_profile_table_names_the_project_spelling_and_a_typo_is_unknown() {
    let found = notices(
        "[agents.profiles.proj2]\nharness = \"claude\"\n\n\
         [profilez.typo]\nharness = \"claude\"\n\n\
         [profiles.good]\nharness = \"claude\"\n",
    );
    assert_eq!(found, vec![pointer(), unknown("profilez")]);
}

#[test]
fn nested_unknown_keys_are_reported_by_their_dotted_path_in_both_agents_shapes() {
    let table = notices(
        r#"
[agents]
env_remind = true

[lsp.servers.ra]
command = ["rust-analyzer"]
extensions = ["rs"]
root-markers = ["Cargo.toml"]
extensons = ["rs"]
"#,
    );
    let entries = notices("[[agents]]\nname = \"build\"\nlanch_command = \"make\"\n");
    assert_eq!(
        [table, entries],
        [
            vec![
                unknown("agents.env_remind"),
                unknown("lsp.servers.ra.extensons"),
            ],
            vec![unknown("agents.0.lanch_command")],
        ]
    );
}

#[test]
fn keys_each_project_reader_reads_draw_no_notice() {
    let table = notices(
        r#"
sentinel = 1

[agents.teams.crew]
leader = "lead"
layout = "lead"
stages = ["Plan"]
scratch-files = ["tmp/"]
consensus = []

[[agents.teams.crew.roles]]
role = "lead"
profile = "lead"
owns = ["Plan"]
model = "opus"
effort = "high"
budget = "5"
auto-compact = "100000"

[profiles.lead]
harness = "claude"
description = "leads"
any-row-key = "the row check owns it"

[subagents.profiles.helper]
harness = "claude"
description = "helps"

[lsp.servers.ra]
kind = "rust-analyzer"
command = ["rust-analyzer"]
extensions = ["rs"]
root-markers = ["Cargo.toml"]
init-options = { check = { command = "clippy" } }
editor-check-on-save = true
wait-timeout = "30s"
memory-estimate = "2G"

[packs]
expect = ["crew/core"]

[tasks.nightly]
command = "make"
cron = "0 0 * * *"

[accounts]
claude = "work"
"#,
    );
    let entries = notices(
        r#"
sentinel = 1

[[agents]]
name = "build"
env = { FOO = "bar" }
"#,
    );
    assert_eq!(
        [table, entries],
        [vec![unknown("sentinel")], vec![unknown("sentinel")]]
    );
}

#[test]
fn keys_only_the_machine_config_reads_name_it_and_others_are_unknown() {
    let found = notices(
        r#"
[throttle]
max-parallel-agents = 1

[keys.bind.normal]
'Alt+x' = { run = "rimz pane zoom" }

[agents]
placement = "pane"
auto-approve-delay = "3m"

[nonsense]
x = 1
"#,
    );
    assert_eq!(
        found,
        vec![
            machine_only("agents.auto-approve-delay"),
            machine_only("agents.placement"),
            machine_only("keys"),
            unknown("nonsense"),
            machine_only("throttle"),
        ]
    );
}

#[test]
fn keys_another_check_reports_draw_no_second_notice() {
    let owned = notices(
        r#"
sentinel = 1

[profiles.lead]
harness = "claude"
descripton = "a row typo the row check owns"

[agents.teams.crew]
layout = "lead"

[[agents.teams.crew.roles]]
role = "lead"
profile = "lead"
tier = "senior"

[tasks.nightly]
command = "make"
cron = "0 0 * * *"
bogus = 1
"#,
    );
    let packs = notices("packs = \"crew/core\"\n\n[profilez.typo]\nharness = \"claude\"\n");
    assert_eq!(
        [owned, packs],
        [vec![unknown("sentinel")], vec![unknown("profilez")]]
    );
}

#[test]
fn a_mistyped_known_value_silences_only_the_keys_inside_it() {
    let found = notices(
        "[lsp]\nbogus = 1\n[lsp.servers.ra]\ncommand = [\"rust-analyzer\"]\nextensions = 123\n\
         root-markers = [\"Cargo.toml\"]\ninside-typo = 1\n\n[agents.profiles.demo]\n\
         harness = \"claude\"\n\n[throttle]\nmax-parallel-agents = 1\n",
    );
    assert_eq!(
        found,
        vec![pointer(), unknown("lsp.bogus"), machine_only("throttle")]
    );
}

#[test]
fn key_text_is_escaped_and_unambiguous() {
    let found =
        notices("\"a\\u001b]0;x\\u0007b\" = 1\n\"agents.fooz\" = 1\n\n[agents]\nfooz = 2\n");
    assert_eq!(
        found,
        vec![
            unknown(r#""a\u001B]0;x\u0007b""#),
            unknown("agents.fooz"),
            unknown(r#""agents.fooz""#),
        ]
    );
    assert!(
        ('\u{10000}'..=char::MAX).all(|ch| !crate::packs::breaks_line(ch)),
        "every line-breaking character sits below U+10000, so four hex digits hold its \\uXXXX escape"
    );
}

#[test]
fn superseded_old_toml_rows_emit_unread_key_notices_while_unclaimed_rows_do_not() {
    let root = tempfile::tempdir().unwrap();
    for (rel, body) in [
        (
            ".rimz/config.toml",
            r#"
[profiles.migrated]
harness = "claude"

[profiles.unclaimed]
harness = "claude"

[subagents.profiles.sub_migrated]
harness = "claude"

[agents.teams.team_migrated]
layout = "a"
"#,
        ),
        (
            ".rimz/agents/migrated.md",
            "---\ndescription: Migrated\nharness: claude\n---\n",
        ),
        (
            ".rimz/subagents/sub_migrated.md",
            "---\ndescription: Sub migrated\nharness: claude\n---\n",
        ),
        (
            ".rimz/teams/team_migrated.md",
            "---\nstages: [Plan]\nroles:\n  - role: lead\n    profile: migrated\n    owns: [Plan]\n---\nBody.\n",
        ),
    ] {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let keys: Vec<String> = project_key_notices(root.path())
        .into_iter()
        .map(|n| n.key().to_owned())
        .collect();
    assert_eq!(
        keys,
        vec![
            "agents.teams.team_migrated",
            "profiles.migrated",
            "subagents.profiles.sub_migrated",
        ]
    );
}

#[test]
fn project_key_notices_respects_machine_agent_commands() {
    if std::env::var_os("RIMZ_TEST_PROJECT_KEY_NOTICES_COMMANDS").is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config::project_file::tests::project_key_notices_respects_machine_agent_commands",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env("RIMZ_TEST_PROJECT_KEY_NOTICES_COMMANDS", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let root = tempfile::tempdir().unwrap();
    for (rel, body) in [
        (
            ".rimz/config.toml",
            "[agents.teams.team_cmd]\nlayout = \"a\"\n",
        ),
        (
            ".rimz/teams/team_cmd.md",
            "---\nstages: [Plan]\nroles:\n  - role: lead\n    profile: claude\n    owns: [Plan]\n---\nBody.\n",
        ),
    ] {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    let core_path = super::super::MachineConfig::config_path();
    let config_root = core_path.parent().unwrap();
    let baseline: Vec<String> = project_key_notices_with(
        root.path(),
        config_root,
        &super::super::CommandsConfig::default(),
    )
    .into_iter()
    .map(|n| n.key().to_owned())
    .collect();
    assert_eq!(baseline, vec!["agents.teams.team_cmd"]);

    std::fs::create_dir_all(config_root).unwrap();
    std::fs::write(&core_path, "[agents.commands]\nteam_cmd = \"echo hi\"\n").unwrap();
    let keys: Vec<String> = project_key_notices(root.path())
        .into_iter()
        .map(|n| n.key().to_owned())
        .collect();
    assert!(
        keys.is_empty(),
        "team colliding with [agents.commands] is not claimed: {keys:?}"
    );
}

fn removed(key: &str, fix: &str) -> (String, String) {
    (
        key.to_owned(),
        format!("project config ignores removed key `{key}`; {fix}"),
    )
}

#[test]
fn removed_repo_keys_emit_removed_notices_even_when_malformed() {
    let valid_table = notices(
        "[agents]\nenv-reminder = false\n\n[[hooks]]\nevent = \"PreToolUse\"\ncommand = \"echo\"\n\n[env]\nFOO = \"1\"\n",
    );
    assert_eq!(
        valid_table,
        vec![
            removed("agents.env-reminder", "set it in ~/.rimz/config.toml"),
            removed("env", "remove it from .rimz/config.toml"),
            removed("hooks", "remove it from .rimz/config.toml"),
        ]
    );

    let malformed_table = notices("[agents]\nenv-reminder = \"yes\"\nhooks = 5\nenv = \"bad\"\n");
    let top_malformed = notices("hooks = 5\nenv = \"bad\"\n[agents]\nenv-reminder = \"yes\"\n");
    assert_eq!(
        top_malformed,
        vec![
            removed("agents.env-reminder", "set it in ~/.rimz/config.toml"),
            removed("env", "remove it from .rimz/config.toml"),
            removed("hooks", "remove it from .rimz/config.toml"),
        ]
    );
    assert!(
        malformed_table
            .iter()
            .any(|(key, _)| key == "agents.env-reminder"),
        "{malformed_table:?}"
    );

    for text in [
        "[[agents]]\nname = \"claude\"\nlaunch_command = \"claude\"\n",
        "[[agents]]\nname = \"claude\"\nlaunch_command = 42\n",
    ] {
        assert_eq!(
            notices(text),
            vec![removed(
                "agents.0.launch_command",
                "remove it from .rimz/config.toml"
            )],
            "{text}"
        );
    }
}

#[test]
fn machine_only_removed_and_task_state_keys_emit_notices() {
    let top = notices(
        "[tiers]\nsenior = ['claude']\n\
         [models.codex]\nsol = { id = 'gpt-6.1-sol' }\n\
         [lsp]\nreserve-percent = 'bad'\nreserve-min = '2G'\nidle-timeout = '1m'\n\
         recycle-factor = 1\nrecycle-min = '0'\n\
         [layout]\nfoo = 1\n\
         [agents]\ngit-reminder = false\nmax-launch-depth = 2\n",
    );
    assert_eq!(
        top,
        vec![
            removed(
                "agents.git-reminder",
                "renamed to `env-reminder`; set `agents.env-reminder` in ~/.rimz/config.toml",
            ),
            removed(
                "agents.max-launch-depth",
                "renamed to `max-chain-length`; set `agents.max-chain-length` in ~/.rimz/config.toml",
            ),
            removed(
                "layout",
                "set `placement` under `[agents]` in ~/.rimz/config.toml and declare teams in <agents_home>/teams/<name>.md",
            ),
            machine_only("lsp.idle-timeout"),
            machine_only("lsp.recycle-factor"),
            machine_only("lsp.recycle-min"),
            machine_only("lsp.reserve-min"),
            machine_only("lsp.reserve-percent"),
            machine_only("models"),
            machine_only("tiers"),
        ]
    );

    let task_state = notices(
        "[tasks.sync]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\n\
         root = 123\ndir = 9\nwait = 'bad'\nwait-meta = 2\ndeadline = 'bad'\n\
         expires = 5\nwatch = 3\nloop-task = 4\nbooked-by = 'bad'\nbooked-tier = 'bad'\n",
    );
    let keys: Vec<&str> = task_state.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "tasks.sync.booked-by",
            "tasks.sync.booked-tier",
            "tasks.sync.deadline",
            "tasks.sync.dir",
            "tasks.sync.expires",
            "tasks.sync.loop-task",
            "tasks.sync.root",
            "tasks.sync.wait",
            "tasks.sync.wait-meta",
            "tasks.sync.watch",
        ]
    );
    for (key, rendered) in &task_state {
        assert!(
            rendered.starts_with(&format!(
                "project config ignores machine-state key `{key}`; "
            )),
            "{rendered}"
        );
    }
}

#[test]
fn middleware_data_rows_are_machine_only() {
    assert_eq!(
        notices("[middleware.data.billing]\ncommand = ['probe', '--json']\nevery = '1m'\n"),
        vec![machine_only("middleware")]
    );
}

#[test]
fn machine_only_account_tables_warn_and_are_ignored_alongside_account_selections() {
    let text = concat!(
        "[accounts]\n",
        "codex = \"work\"\n\n",
        "[accounts.capacity.codex]\n",
        "pro = 100\n\n",
        "[accounts.budget]\n",
        "codex = \"50/day\"\n\n",
        "[accounts.use]\n",
        "claude = \"personal\"\n\n",
        "[accounts.claude.work]\n",
        "home = \"/tmp/claude-work\"\n\n",
        "[accounts.nonsense]\n",
        "x = 1\n",
    );
    let doc: toml::Value = toml::from_str(text).unwrap();
    let parsed: Result<ProjectFile, _> = doc.try_into();
    assert!(
        parsed.is_ok(),
        "ProjectFile must tolerate machine-only [accounts.*] tables: {:?}",
        parsed.err()
    );
    assert_eq!(
        notices(text),
        vec![
            machine_only("accounts.budget"),
            machine_only("accounts.capacity"),
            machine_only("accounts.claude"),
            unknown("accounts.nonsense"),
            machine_only("accounts.use"),
        ]
    );
}
