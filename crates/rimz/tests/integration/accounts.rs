//! Integration coverage for `rimz accounts add|list|remove`.

use std::path::Path;
use std::process::Output;

use serde_json::{Value, json};

use crate::common::{
    CommandTimeoutExt, Env, exec_args, hermetic_providers as hermetic, path_with_front,
    provider_bin, write_env_dump_shim, write_fake_login_shell,
};

fn accounts(env: &Env, args: &[&str]) -> Output {
    hermetic(env, &mut env.rimz())
        .arg("accounts")
        .args(args)
        .output()
        .expect("run rimz accounts")
}

#[test]
fn launch_account_link_upkeep_is_recorded_without_console_or_card_warnings() {
    let env = Env::new();
    env.record(&env.project_root);
    let home = env.home_root.join("work-account");
    let native = env.home_root.join(".claude");
    for root in [&home, &native] {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("settings.json"), "{}").unwrap();
        std::fs::write(root.join("history.jsonl"), "history").unwrap();
    }
    std::os::unix::fs::symlink(
        native.join("policy-limits.json"),
        home.join("policy-limits.json"),
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!("[accounts.claude.work]\nhome = '{}'\n", home.display()),
    )
    .unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::new(
            env.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "agent",
            "agent.launched",
            json!({"agent_id": "link-launch", "launch_id": "link-launch",
                "agent_name": "link-agent", "agent_name_explicit": true, "state": "starting"}),
        ))
        .unwrap();
    let mut request = rimz::harness::launch::ExecRequest::bare_launch(
        rimz::ids::AgentKind::new_unchecked("claude"),
        Vec::new(),
    );
    request.identity.launch_id = Some("link-launch".into());
    request.identity.name = Some("link-agent".into());
    request.identity.params.login = Some("work".parse().unwrap());
    request.identity.params.isolation = Some(rimz::config::Isolation::Host);
    let shell = write_fake_login_shell(&env, "link-shell", &[]);
    let shim = write_env_dump_shim(&env, "claude");
    let output = env
        .rimz()
        .args(exec_args(&env, &request))
        .env("SHELL", shell)
        .env("PATH", path_with_front(&shim))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", env.home_root.join("link-env"))
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let warnings: Vec<_> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("rimz: claude@work account: "))
        .collect();
    let aside = aside(&home);
    let expected = format!(
        "moved {} aside to {}; the account now reads the copy in {}",
        home.join("settings.json").display(),
        aside.join("settings.json").display(),
        native.display(),
    );
    assert_eq!(warnings, [expected.as_str()], "{stderr}");
    let shown = env
        .rimz()
        .args(["agents", "show", "@link-agent", "--json"])
        .bounded_output()
        .unwrap();
    assert!(shown.status.success(), "{shown:?}");
    let shown: Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(
        shown["agent"]["launch_warnings"],
        json!([format!("claude@work account: {expected}")])
    );
    let state = env.store().paths().clone();
    let sink =
        rimz::diag::DiagSink::under(state.root, state.workspace_id, workspace.session_name, None);
    let log = std::fs::read_to_string(sink.log_path().unwrap()).unwrap();
    let records: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record["event"]["kind"] == "account_links_maintained")
        .collect();
    assert_eq!(records.len(), 1, "{log}");
    assert_eq!(records[0]["event"]["login"], "claude@work");
    assert_eq!(
        records[0]["event"]["account_home"],
        home.display().to_string()
    );
    assert_eq!(
        records[0]["event"]["removed"],
        json!(["policy-limits.json"])
    );
    assert_eq!(
        records[0]["event"]["aside_dir"],
        aside.display().to_string()
    );
    assert_eq!(records[0]["event"]["set_aside"], json!(["history.jsonl"]));
    assert_eq!(records[0]["event"]["repeated"], json!([]));
    assert_eq!(records[0]["severity"], "info");
}

#[test]
fn accounts_json_keeps_day_and_month_budget_fields_separate() {
    use rimz::agents::spending::{
        ProviderSpendingCache, SpendTally, SpendWindow, utc_month_start_secs,
        write_provider_spending_cache,
    };
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[accounts.budget]\nclaude = '10/month'\n",
    )
    .unwrap();
    crate::common::write_path_shim(
        &provider_bin(&env),
        "claude",
        concat!(
            "case \"$1\" in\n--version) echo '2.1.0 (Claude Code)';;\n",
            "auth) echo '{\"loggedIn\":true,\"authMethod\":\"api_key\"}';;\nesac",
        ),
    );
    let key: rimz::ids::LoginKey = "claude@default".parse().unwrap();
    let now = jiff::Timestamp::now();
    let recorded = SpendWindow {
        usd: 99.0,
        sessions: 1,
        ..Default::default()
    };
    let tally = SpendTally {
        month: recorded.clone(),
        year: recorded,
        ..Default::default()
    };
    let mut cache = ProviderSpendingCache {
        month_cutoff_secs: utc_month_start_secs(now.as_second() as u64).unwrap(),
        month_by_login: [(
            key.clone(),
            SpendWindow {
                usd: 6.0,
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    };
    cache.spending.by_login.insert(key, tally.clone());
    cache
        .spending
        .by_provider
        .insert("claude".to_owned(), tally);
    write_provider_spending_cache(&env.runtime_paths().shared_provider_spending_path(), &cache);
    let rows: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["show", "claude", "--json"]))).unwrap();
    assert_eq!(rows[0]["day_budget"], Value::Null);
    assert_eq!(
        rows[0]["month_budget"],
        json!({"cap_usd":10.0,"spend_usd":6.0,"parked":false})
    );
    let detail = succeeded(&accounts(&env, &["show", "claude"]));
    assert!(detail.contains("$6.00 of $10.00/month"), "{detail}");
}

#[test]
fn unsupported_login_check_does_not_claim_logout() {
    let env = Env::new();
    crate::common::write_path_shim(&provider_bin(&env), "kiro-cli", "echo 2.31.0");
    succeeded(
        &hermetic(&env, &mut env.rimz())
            .args(["hooks", "install", "kiro"])
            .output()
            .unwrap(),
    );
    let rows: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["show", "kiro", "--json"]))).unwrap();
    let row = &rows[0];
    assert_eq!(row["login"], "logged_out", "retain the raw probe record");
    assert_eq!(row["status"], "ready", "{row}");
    assert_eq!(row.get("problem"), None, "{row}");
    for args in [&["--all"][..], &["show", "kiro"][..]] {
        let text = succeeded(&accounts(&env, args));
        assert!(text.contains("no login check"), "{text}");
        assert!(
            !text.contains("logged out") && !text.contains("log in once"),
            "{text}"
        );
    }
}

#[test]
fn unavailable_login_probe_keeps_accounts_stderr_quiet() {
    let env = Env::new();
    crate::common::write_path_shim(
        &provider_bin(&env),
        "claude",
        "case \"$1\" in --version) echo 2.1.304;; auth) exit 42;; esac",
    );
    succeeded(
        &hermetic(&env, &mut env.rimz())
            .args(["hooks", "install", "claude"])
            .output()
            .unwrap(),
    );
    let plain = accounts(&env, &["--refresh"]);
    let text = succeeded(&plain);
    assert!(
        plain.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    assert!(
        text.lines()
            .any(|line| line.starts_with("Not checked, launches proceed:")
                && line.contains("claude (login read failed: exited 42)")),
        "{text}"
    );
}

#[test]
fn antigravity_windows_come_from_one_usage_print_per_list() {
    let env = Env::new();
    let calls = env.home_root.join("agy-calls.log");
    let at = |hours| (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(hours)).to_string();
    let answer = json!({"status": "SUCCESS", "num_turns": 0, "command": {"name": "usage", "data": {
        "groups": [{"name": "Gemini", "buckets": [
            {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.25, "reset_time": at(2)},
            {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.5, "reset_time": at(72)}
        ]}]
    }}});
    crate::common::write_path_shim(
        &provider_bin(&env),
        "agy",
        &format!(
            "printf '%s\\n' \"$*\" >> '{}'\nprintf '%s\\n' '{answer}'",
            calls.display()
        ),
    );
    succeeded(
        &hermetic(&env, &mut env.rimz())
            .args(["hooks", "install", "antigravity"])
            .output()
            .unwrap(),
    );
    let _ = std::fs::remove_file(&calls);
    let list = hermetic(&env, &mut env.rimz())
        .args(["accounts", "list", "--json"])
        .env("RIMZ_OAUTH_USAGE_OFFLINE", "0")
        .output()
        .unwrap();
    let rows: Value = serde_json::from_str(&succeeded(&list)).unwrap();
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["account"]
                .as_str()
                .is_some_and(|name| name.starts_with("antigravity"))
        })
        .unwrap_or_else(|| panic!("no antigravity row in {rows}"));
    let windows: Vec<_> = row["windows"]
        .as_array()
        .unwrap_or_else(|| panic!("{row}"))
        .iter()
        .map(|window| {
            (
                window["duration_mins"].clone(),
                window["used_percentage"].clone(),
            )
        })
        .collect();
    assert_eq!(
        windows,
        [(json!(300), json!(75)), (json!(10_080), json!(50))],
        "{row}"
    );
    let log = std::fs::read_to_string(&calls).unwrap_or_default();
    assert_eq!(
        log, "-p /usage --output-format json\n",
        "one agy start serves the whole list"
    );
}

#[test]
fn an_antigravity_plugin_without_its_server_file_is_missing_hooks_until_reinstalled() {
    let env = Env::new();
    crate::common::write_path_shim(&provider_bin(&env), "agy", "exit 1");
    let install = || {
        succeeded(
            &hermetic(&env, &mut env.rimz())
                .args(["hooks", "install", "antigravity"])
                .output()
                .unwrap(),
        )
    };
    let agy_row = || {
        let rows: Value =
            serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| {
                row["account"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("antigravity"))
            })
            .cloned()
            .unwrap_or_else(|| panic!("no antigravity row in {rows}"))
    };
    install();
    let server_file = env
        .home_root
        .join(".gemini/config/plugins/rimz/mcp_config.json");
    assert!(server_file.is_file());
    assert_ne!(agy_row()["status"], "hooks_missing");
    for stale in [None, Some("{}")] {
        match stale {
            None => std::fs::remove_file(&server_file).unwrap(),
            Some(bytes) => std::fs::write(&server_file, bytes).unwrap(),
        }
        let row = agy_row();
        assert_eq!(row["status"], "hooks_missing", "{stale:?}: {row}");
        let problem = row["problem"].as_str().unwrap_or_default();
        assert!(
            problem.starts_with("RimZ hooks are missing for antigravity account `default` at `")
                && problem.ends_with("`; run `rimz hooks install antigravity`"),
            "{stale:?}: {problem}"
        );
        install();
        let row = agy_row();
        assert_ne!(row["status"], "hooks_missing", "{stale:?}: {row}");
    }
}

#[test]
fn single_markers_disappear_but_filtered_multi_account_markers_remain() {
    let env = Env::new();
    crate::common::write_path_shim(
        &provider_bin(&env),
        "claude",
        r#"case "$1" in --version) echo 2.1.304;; auth) printf '{"loggedIn":true,"subscriptionType":"pro"}\n';; esac"#,
    );
    succeeded(
        &hermetic(&env, &mut env.rimz())
            .args(["hooks", "install", "claude"])
            .output()
            .unwrap(),
    );
    let single = succeeded(&accounts(&env, &["show", "claude"]));
    assert!(!single.contains('●') && !single.contains('○'), "{single}");
    assert!(!single.contains("next launch"), "{single}");
    succeeded(&accounts(&env, &["add", "claude", "work"]));
    let default = succeeded(&accounts(&env, &["show", "claude@default"]));
    assert!(default.starts_with("● Claude"), "{default}");
    assert!(
        default.contains("● next launch from here (machine default)"),
        "{default}"
    );
    succeeded(&accounts(&env, &["use", "--global", "claude", "work"]));
    let named = succeeded(&accounts(&env, &["show", "claude@work"]));
    assert!(named.starts_with("● Claude · claude@work"), "{named}");
    assert!(
        named.contains("● next launch from here (machine default)"),
        "{named}"
    );
}

#[test]
fn bare_accounts_runs_list() {
    let env = Env::new();
    let bare = succeeded(&accounts(&env, &[]));
    assert_eq!(
        bare,
        "No provider is set up here; `rimz accounts --all` lists every supported one.\n"
    );
    assert!(!bare.contains("KIND") && !bare.contains("STATUS"), "{bare}");
    assert_eq!(bare, succeeded(&accounts(&env, &["list"])));
}

#[test]
fn global_receipt_reports_unknown_when_the_previous_selection_cannot_resolve() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    succeeded(
        &env.rimz()
            .args(["config", "set", "accounts.use.kimi", "work"])
            .output()
            .unwrap(),
    );
    let used = succeeded(
        &hermetic(&env, &mut env.rimz())
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("use.trace"))
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1m ago]\n", workspace.session_name),
            )
            .args(["accounts", "use", "--global", "kimi", "default"])
            .output()
            .unwrap(),
    );
    assert!(used.contains("count unknown"), "{used}");
}

#[test]
fn global_receipt_counts_only_agents_in_rooms_following_the_machine() {
    use rimz::ids::{AgentKind, AgentSessionId, PaneId};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let env = Env::new();
    succeeded(&accounts(&env, &["add", "claude", "work"]));
    let mut sessions = String::new();
    for (index, selection) in ["machine", "pin", "project"].into_iter().enumerate() {
        let root = env.home_root.join(selection);
        env.record(&root);
        let workspace = env.resolve_workspace(&root);
        let store = env.store_for(&root);
        if selection == "pin" {
            store
                .switch_room_login(
                    &workspace,
                    &AgentKind::new_unchecked("claude"),
                    &rimz::ids::LoginName::default_login(),
                )
                .unwrap();
        } else if selection == "project" {
            env.write_config(&root, "[accounts]\nclaude = 'default'\n");
            succeeded(
                &env.rimz()
                    .current_dir(&root)
                    .args(["trust", "grant"])
                    .output()
                    .unwrap(),
            );
        }
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id,
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: AgentSessionId::from(selection),
                    launch_id: None,
                    agent_name: selection.to_owned(),
                    agent_name_explicit: true,
                    launch: Default::default(),
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(
                        rimz::MuxName::Zellij,
                        format!("terminal_{index}"),
                    )),
                    runtime_owner: None,
                    worktree_path: Some(root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        sessions.push_str(&format!("{} [Created 1m ago]\n", workspace.session_name));
    }
    let used = succeeded(
        &hermetic(&env, &mut env.rimz())
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("use.trace"))
            .env("RIMZ_TEST_ZELLIJ_LIST_SESSIONS", sessions)
            .args(["accounts", "use", "--global", "claude", "work"])
            .output()
            .unwrap(),
    );
    assert!(
        used.contains("new launches only; 1 running claude agent(s) stay on claude@default"),
        "{used}"
    );
}

fn succeeded(output: &Output) -> String {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn failed(output: &Output) -> String {
    assert!(!output.status.success(), "unexpected success");
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn accounts_add_receipt_finishes_new_codex_setup_outside_room() {
    let env = Env::new();
    let home = env.rimz_home().join("accounts/codex/work");
    let added = succeeded(&accounts(&env, &["add", "codex", "work"]));
    assert_eq!(
        added,
        format!(
            "✓ codex account work created at ~/rimz-home/accounts/codex/work\n  shares sessions, history, and settings with ~/.codex\n  RimZ hooks installed\n\nFinish setup: log in when codex starts, then run /hooks inside codex and trust the RimZ hooks.\n  CODEX_HOME={} CODEX_SQLITE_HOME={} codex\n",
            home.display(),
            env.home_root.join(".codex").display(),
        )
    );
}

#[test]
fn accounts_add_receipt_only_requests_hook_trust_on_codex_rerun() {
    let env = Env::new();
    succeeded(&accounts(&env, &["add", "codex", "work"]));
    env.record(&env.project_root);
    let rerun = succeeded(&room_accounts(&env, &["add", "codex", "work"]));
    assert_eq!(
        rerun,
        format!(
            "✓ codex account work at ~/rimz-home/accounts/codex/work\n  shares sessions, history, and settings with ~/.codex\n  RimZ hooks installed\n\nFinish setup: run /hooks inside codex and trust the RimZ hooks.\n  CODEX_HOME={} CODEX_SQLITE_HOME={} codex\n",
            env.rimz_home().join("accounts/codex/work").display(),
            env.home_root.join(".codex").display(),
        )
    );
}

#[test]
fn accounts_add_receipt_omits_setup_after_codex_hooks_are_trusted() {
    let env = Env::new();
    let home = env.rimz_home().join("accounts/codex/work");
    succeeded(&accounts(&env, &["add", "codex", "work"]));
    trust_codex_account(&env, &home);
    let rerun = succeeded(&accounts(&env, &["add", "codex", "work"]));
    assert_eq!(
        rerun,
        "✓ codex account work at ~/rimz-home/accounts/codex/work\n  shares sessions, history, and settings with ~/.codex\n  RimZ hooks installed\n"
    );
}

#[test]
fn accounts_add_receipt_uses_login_command_for_a_stopped_standalone_account() {
    let env = Env::new();
    env.record(&env.project_root);
    let added = succeeded(&room_accounts(
        &env,
        &["add", "codex", "work", "--history", "standalone"],
    ));
    assert_eq!(
        added,
        format!(
            "✓ codex account work created at ~/rimz-home/accounts/codex/work\n  shares settings with ~/.codex; keeps its own sessions and history\n  RimZ hooks installed\n\nFinish setup: log in when codex starts, then run /hooks inside codex and trust the RimZ hooks.\n  CODEX_HOME={} codex\n",
            env.rimz_home().join("accounts/codex/work").display(),
        )
    );
}

#[cfg(unix)]
#[test]
fn accounts_add_receipt_uses_room_launch_only_for_a_live_session() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::write_path_shim(
        &provider_bin(&env),
        "tmux",
        r#"
if [ "$1" = -S ]; then shift 3; fi
if [ "$1" = -V ]; then printf 'tmux 3.5\n'; exit 0; fi
if [ "$1" = list-sessions ] && [ -n "$RIMZ_TEST_TMUX_SESSION" ]; then
    printf '%s\n' "$RIMZ_TEST_TMUX_SESSION"
    exit 0
fi
exit 1"#,
    );
    let login = format!(
        "  CODEX_HOME={} CODEX_SQLITE_HOME={} codex",
        env.rimz_home().join("accounts/codex/work").display(),
        env.home_root.join(".codex").display(),
    );
    for (session, command) in [
        (
            workspace.session_name.as_str(),
            "  rimz agents codex --account work",
        ),
        ("another-room", login.as_str()),
        ("", login.as_str()),
    ] {
        let added = succeeded(
            &hermetic(&env, &mut env.rimz())
                .envs(rimz::workspace::pin_env(
                    &workspace.workspace_id,
                    &workspace.project_root,
                ))
                .env("RIMZ_TEST_TMUX_SESSION", session)
                .args(["--mux", "tmux", "accounts", "add", "codex", "work"])
                .output()
                .unwrap(),
        );
        assert_eq!(added.lines().last(), Some(command), "{session:?}");
    }
}

#[test]
fn accounts_add_receipt_falls_back_when_room_runtime_is_unusable() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let output = hermetic(&env, &mut env.rimz())
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ))
        .env("XDG_RUNTIME_DIR", env.home_root.join("runtime".repeat(30)))
        .args(["accounts", "add", "claude", "work"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "receipt room lookup must not refuse account creation: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        succeeded(&output),
        format!(
            "✓ claude account work created at ~/rimz-home/accounts/claude/work\n  shares sessions, history, and settings with ~/.claude\n  RimZ hooks installed\n\nFinish setup: log in when claude starts.\n  CLAUDE_CONFIG_DIR={} claude\n",
            env.rimz_home().join("accounts/claude/work").display(),
        )
    );
}

fn room_accounts(env: &Env, args: &[&str]) -> Output {
    let workspace = env.resolve_workspace(&env.project_root);
    hermetic(env, &mut env.rimz())
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ))
        .arg("accounts")
        .args(args)
        .output()
        .unwrap()
}

fn trust_codex_account(env: &Env, home: &Path) {
    crate::common::trust_codex_hooks(env);
    let native = env.agent_config_path("codex");
    let config = home.join("config.toml");
    let mut table: toml::Table = std::fs::read_to_string(&config).unwrap().parse().unwrap();
    let state = table["hooks"]["state"].as_table_mut().unwrap();
    let prefix = format!("{}:", native.display());
    let account_state = state
        .iter()
        .filter_map(|(key, value)| {
            let event = key.strip_prefix(prefix.as_str())?;
            Some((format!("{}:{event}", config.display()), value.clone()))
        })
        .collect::<Vec<_>>();
    state.extend(account_state);
    std::fs::write(&config, toml::to_string(&table).unwrap()).unwrap();
}

#[cfg(unix)]
#[test]
fn room_account_reset_unpins_and_follows_the_machine_selection() {
    let env = Env::new();
    succeeded(&accounts(&env, &["add", "codex", "work"]));
    trust_codex_account(&env, &env.rimz_home().join("accounts/codex/work"));
    succeeded(&accounts(&env, &["add", "claude", "team"]));
    succeeded(&accounts(&env, &["use", "--global", "codex", "work"]));
    env.record(&env.project_root);
    succeeded(&room_accounts(&env, &["use", "codex", "default"]));
    succeeded(&room_accounts(&env, &["use", "claude", "team"]));
    env.store()
        .begin_agent_launch_batch(
            &[rimz::store::writer::AgentLaunchRequest {
                kind: rimz::ids::AgentKind::new_unchecked("codex"),
                login: rimz::store::writer::LaunchLogin::RoomDefault,
                agent_id: rimz::ids::AgentSessionId::from("reset-runner"),
                name: rimz::store::writer::AgentLaunchName::Explicit("runner".to_owned()),
                launch: rimz::agents::LaunchParams::default(),
                run_id: None,
                prompt: None,
            }],
            rimz::store::writer::AgentLaunchScope {
                session_name: env.resolve_workspace(&env.project_root).session_name,
                cwd: env.project_root.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let config = env.rimz_home().join("config.toml");
    let before = std::fs::read(&config).unwrap();
    let reset = succeeded(&room_accounts(&env, &["use", "--reset", "codex"]));
    assert_eq!(
        reset.trim(),
        "this room now follows the machine default for codex (`codex@work`); new launches only; 1 running codex agent(s) stay on codex@default"
    );
    let record = rimz::workspace::record::read(&env.store().paths().workspace_record).unwrap();
    assert_eq!(
        serde_json::to_value(record).unwrap()["pins"],
        json!({"claude": "team"})
    );
    assert_eq!(
        succeeded(&room_accounts(&env, &["use", "--reset", "codex"])).trim(),
        "this room already follows the machine default for codex (`codex@work`)"
    );
    assert_eq!(std::fs::read(&config).unwrap(), before);
    succeeded(&accounts(&env, &["use", "--global", "codex", "default"]));
    let rows: Value =
        serde_json::from_str(&succeeded(&room_accounts(&env, &["list", "--json"]))).unwrap();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|row| row["account"] == "codex@default" && row["active"] == true)
    );
    let workspace = env.resolve_workspace(&env.project_root);
    let output = hermetic(&env, &mut env.rimz())
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ))
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("launch.trace"))
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("ZELLIJ_PANE_ID", "1")
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1m ago]\n", workspace.session_name),
        )
        .env("RIMZ_TEST_ZELLIJ_LIST_PANES", "[]")
        .args([
            "agents",
            "codex",
            "--name",
            "after-switch",
            "--new-tab",
            "--isolation",
            "host",
        ])
        .output()
        .unwrap();
    succeeded(&output);
    let snapshot = env.store().snapshot_cached().unwrap();
    let launched = snapshot
        .agents
        .iter()
        .find(|agent| agent.name.as_deref() == Some("after-switch"))
        .unwrap();
    assert_eq!(
        launched.login, None,
        "the consumer launch stamp follows the changed machine selection"
    );
    let reset = succeeded(&room_accounts(&env, &["use", "--reset", "codex"]));
    assert!(
        reset.contains("follows the provider default for codex (`codex@default`)"),
        "{reset}"
    );
}

#[test]
fn global_account_switch_refuses_failed_preflight_without_writing() {
    let env = Env::new();
    let home = env.home_root.join("missing-home");
    succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--home", home.to_str().unwrap()],
    ));
    std::fs::remove_dir_all(&home).unwrap();
    let config = env.rimz_home().join("config.toml");
    let before = std::fs::read(&config).unwrap();
    let error = failed(&accounts(&env, &["use", "--global", "claude", "work"]));
    assert!(error.contains("is not a directory"), "{error}");
    assert_eq!(std::fs::read(&config).unwrap(), before);

    succeeded(&accounts(&env, &["add", "codex", "untrusted"]));
    let before = std::fs::read(&config).unwrap();
    let error = failed(&accounts(&env, &["use", "--global", "codex", "untrusted"]));
    assert!(error.contains("/hooks"), "{error}");
    assert_eq!(std::fs::read(&config).unwrap(), before);
}

#[test]
fn selecting_a_mounted_account_without_bubblewrap_refuses_without_writing() {
    let reason = format!(
        "antigravity accounts run in a mount view, which needs Linux and bubblewrap\n  {}",
        if cfg!(target_os = "linux") {
            "bwrap is not on PATH; install bubblewrap"
        } else {
            "this host is not Linux"
        }
    );
    let refuses = |error: String| {
        assert!(error.contains(&reason), "{error}");
        assert!(!error.contains("isolation"), "{error}");
    };
    let env = Env::new();
    let home = env.home_root.join("agy-work");
    let no_bwrap = env.home_root.join("no-bwrap-bin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&no_bwrap).unwrap();
    let config = env.rimz_home().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "[accounts.antigravity.work]\nhome = '{}'\nhistory = 'standalone'\n",
            home.display()
        ),
    )
    .unwrap();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let record = env.store().paths().workspace_record.clone();
    let config_before = std::fs::read(&config).unwrap();
    let record_before = std::fs::read(&record).unwrap();
    let run = |args: &[&str]| {
        hermetic(&env, &mut env.rimz())
            .env("PATH", &no_bwrap)
            .envs(rimz::workspace::pin_env(
                &workspace.workspace_id,
                &workspace.project_root,
            ))
            .arg("accounts")
            .args(args)
            .output()
            .unwrap()
    };

    refuses(failed(&run(&["add", "antigravity", "other"])));
    refuses(failed(&run(&[
        "add",
        "antigravity",
        "other",
        "--history",
        "standalone",
    ])));
    refuses(failed(&run(&["use", "--global", "antigravity", "work"])));
    refuses(failed(&run(&["use", "antigravity", "work"])));
    assert_eq!(std::fs::read(&config).unwrap(), config_before);
    assert_eq!(std::fs::read(&record).unwrap(), record_before);

    succeeded(&run(&["use", "--global", "antigravity", "default"]));
    succeeded(&run(&["use", "--reset", "antigravity"]));
}

#[test]
fn invalid_kind_keeps_its_error_and_default_beside_healthy_accounts() {
    invalid_kind_report(false);
}

#[test]
fn doctor_invalid_kind_keeps_its_error_and_default_beside_healthy_accounts() {
    invalid_kind_report(true);
}

fn invalid_kind_report(doctor: bool) {
    let env = Env::new();
    crate::common::write_path_shim(&provider_bin(&env), "codex", "echo 0.0.0");
    succeeded(&accounts(&env, &["add", "claude", "work"]));
    let config = env.rimz_home().join("config.toml");
    let mut machine = std::fs::read_to_string(&config).unwrap();
    machine.push_str("\n[accounts.codex.work]\nhome = '/srv/duplicate'\n[accounts.codex.dup]\nhome = '/srv/duplicate'\n");
    std::fs::write(config, machine).unwrap();
    let output = if doctor {
        hermetic(&env, &mut env.rimz())
            .args(["doctor", "--json"])
            .output()
            .unwrap()
    } else {
        accounts(&env, &["list", "--json"])
    };
    let report: Value = serde_json::from_str(&succeeded(&output)).unwrap();
    let warning = String::from_utf8_lossy(&output.stderr);
    if doctor {
        let human_output = hermetic(&env, &mut env.rimz())
            .arg("doctor")
            .output()
            .unwrap();
        let human = succeeded(&human_output);
        assert!(
            human.lines().any(|row| row.contains("codex")
                && row.contains("default")
                && row.contains("already used by")),
            "failed kind retains its default ACCOUNTS row and error: {human}"
        );
        assert!(
            human
                .lines()
                .any(|row| row.contains("config.toml is invalid")
                    && row.contains("give each account its own directory")
                    && row.contains("other settings in this file apply")),
            "MACHINE CONFIG row carries the fix and keeps the file's other settings: {human}"
        );
        for output in [&output, &human_output] {
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                !stderr.contains("give each account its own directory"),
                "declaration errors belong in the report, not stderr: {stderr}"
            );
        }
    } else {
        assert!(
            warning.contains("give each account its own directory"),
            "{warning}"
        );
    }
    let rows = if doctor {
        &report["accounts"]["ready"]["rows"]
    } else {
        &report
    };
    let rows = rows.as_array().unwrap();
    assert!(
        rows.iter().any(|row| if doctor {
            row["kind"] == "claude" && row["name"] == "work"
        } else {
            row["account"] == "claude@work"
        }),
        "{rows:?}"
    );
    let default = rows
        .iter()
        .find(|row| {
            if doctor {
                row["kind"] == "codex" && row["name"] == "default"
            } else {
                row["account"] == "codex@default"
            }
        })
        .expect("failed kind retains its default row");
    assert!(
        default["problem"]
            .as_str()
            .unwrap()
            .contains("give each account its own directory")
    );
    if !doctor {
        assert_eq!(default["active"], false);
        assert_eq!(default["active_source"], Value::Null);
        assert_eq!(default["active_error"], Value::Null);
        let human = succeeded(&accounts(&env, &["list", "--all"]));
        assert!(human.contains("Other providers"), "{human}");
        assert!(
            human.contains("give each account its own directory"),
            "{human}"
        );
        let default_row = human
            .lines()
            .find(|row| row.trim_start().starts_with("Codex ") && row.contains("unavailable"))
            .expect("failed kind retains its unavailable default row in Other providers");
        assert_eq!(default["default_for"], json!([]), "{human}");
        assert_eq!(default["machine_default"], false, "{human}");
        assert!(
            !default_row.contains('○') && !default_row.contains('●'),
            "{human}"
        );
    }
}

#[test]
fn room_account_reset_uses_project_trust_and_never_writes_on_refusal() {
    let env = Env::new();
    succeeded(&accounts(&env, &["add", "codex", "work"]));
    trust_codex_account(&env, &env.rimz_home().join("accounts/codex/work"));
    env.record(&env.project_root);
    succeeded(&room_accounts(&env, &["use", "codex", "default"]));
    let project_config = env.project_root.join(".rimz/config.toml");
    std::fs::create_dir_all(project_config.parent().unwrap()).unwrap();
    std::fs::write(&project_config, "[accounts]\ncodex = \"work\"\n").unwrap();
    let path = env.store().paths().workspace_record.clone();
    let before = std::fs::read(&path).unwrap();
    let error = failed(&room_accounts(&env, &["use", "--reset", "codex"]));
    assert!(
        error.contains("account:codex") && error.contains("rimz trust grant account:codex"),
        "{error}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    succeeded(&env.rimz().args(["trust", "grant"]).output().unwrap());
    let reset = succeeded(&room_accounts(&env, &["use", "--reset", "codex"]));
    assert!(
        reset.contains("follows the project default for codex (`codex@work`)"),
        "{reset}"
    );
    let before = std::fs::read(&path).unwrap();
    std::fs::write(&project_config, "[accounts]\ncodex = \"default\"\n").unwrap();
    let error = failed(&room_accounts(&env, &["use", "--reset", "codex"]));
    assert!(
        error.contains("changed") && error.contains("rimz trust grant account:codex"),
        "{error}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn room_account_reset_refuses_a_missing_home_without_writing() {
    let env = Env::new();
    let home = env.home_root.join("missing-home");
    succeeded(&accounts(
        &env,
        &["add", "codex", "work", "--home", home.to_str().unwrap()],
    ));
    trust_codex_account(&env, &home);
    succeeded(&accounts(&env, &["use", "--global", "codex", "work"]));
    env.record(&env.project_root);
    succeeded(&room_accounts(&env, &["use", "codex", "default"]));
    std::fs::remove_dir_all(home).unwrap();
    let path = env.store().paths().workspace_record.clone();
    let before = std::fs::read(&path).unwrap();
    let error = failed(&room_accounts(&env, &["use", "--reset", "codex"]));
    assert!(
        error.contains("is not a directory; run `rimz accounts add codex work`"),
        "{error}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn room_account_reset_refuses_outside_a_room() {
    let env = Env::new();
    let error = failed(&accounts(&env, &["use", "--reset", "codex"]));
    assert!(
        error.contains(
            "`rimz accounts use --reset` unpins the running room it is run inside; run it inside one, or run `rimz accounts use --global <kind> default` to clear a machine default"
        ),
        "{error}"
    );
    assert!(!error.contains("pass --global"), "{error}");
}

#[test]
fn room_account_reset_refuses_unreadable_core_without_writing() {
    let env = Env::new();
    env.record(&env.project_root);
    let path = env.store().paths().workspace_record.clone();
    let before = std::fs::read(&path).unwrap();
    std::fs::write(env.rimz_home().join("config.toml"), "[accounts.use\n").unwrap();
    let error = failed(&room_accounts(&env, &["use", "--reset", "codex"]));
    assert!(
        error.contains("cannot reset this room's account") && error.contains("rimz config get"),
        "{error}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn room_account_reset_all_unpins_every_kind_with_alphabetical_receipts() {
    let env = Env::new();
    succeeded(&accounts(&env, &["add", "codex", "work"]));
    trust_codex_account(&env, &env.rimz_home().join("accounts/codex/work"));
    succeeded(&accounts(&env, &["add", "claude", "team"]));
    succeeded(&accounts(&env, &["use", "--global", "codex", "work"]));
    let project_config = env.project_root.join(".rimz/config.toml");
    std::fs::create_dir_all(project_config.parent().unwrap()).unwrap();
    std::fs::write(&project_config, "[accounts]\nclaude = \"team\"\n").unwrap();
    succeeded(&env.rimz().args(["trust", "grant"]).output().unwrap());
    env.record(&env.project_root);
    succeeded(&room_accounts(&env, &["use", "codex", "default"]));
    succeeded(&room_accounts(&env, &["use", "claude", "default"]));
    env.store()
        .begin_agent_launch_batch(
            &[rimz::store::writer::AgentLaunchRequest {
                kind: rimz::ids::AgentKind::new_unchecked("codex"),
                login: rimz::store::writer::LaunchLogin::RoomDefault,
                agent_id: rimz::ids::AgentSessionId::from("bulk-reset-runner"),
                name: rimz::store::writer::AgentLaunchName::Explicit("runner".to_owned()),
                launch: rimz::agents::LaunchParams::default(),
                run_id: None,
                prompt: None,
            }],
            rimz::store::writer::AgentLaunchScope {
                session_name: env.resolve_workspace(&env.project_root).session_name,
                cwd: env.project_root.clone(),
                branch: None,
                description: None,
            },
        )
        .unwrap();
    let config = env.rimz_home().join("config.toml");
    let before_config = std::fs::read(&config).unwrap();
    let reset = succeeded(&room_accounts(&env, &["use", "--reset"]));
    assert_eq!(
        reset.trim(),
        concat!(
            "this room now follows the project default for claude (`claude@team`); new launches only; 0 running claude agent(s) stay on claude@default\n",
            "this room now follows the machine default for codex (`codex@work`); new launches only; 1 running codex agent(s) stay on codex@default",
        ),
        "{reset}"
    );
    let record = rimz::workspace::record::read(&env.store().paths().workspace_record).unwrap();
    let record_json = serde_json::to_value(record).unwrap();
    assert!(
        record_json.get("pins").is_none(),
        "bulk reset clears every pin: {record_json}"
    );
    assert_eq!(std::fs::read(&config).unwrap(), before_config);

    let before_record = std::fs::read(&env.store().paths().workspace_record).unwrap();
    let repeat = succeeded(&room_accounts(&env, &["use", "--reset"]));
    assert_eq!(
        repeat.trim(),
        "this room already follows defaults (no pinned accounts)",
        "{repeat}"
    );
    assert_eq!(
        std::fs::read(&env.store().paths().workspace_record).unwrap(),
        before_record
    );
}

#[test]
fn room_account_reset_all_when_nothing_pinned_is_a_noop_without_provider_checks() {
    let env = Env::new();
    env.record(&env.project_root);
    let project_config = env.project_root.join(".rimz/config.toml");
    std::fs::create_dir_all(project_config.parent().unwrap()).unwrap();
    std::fs::write(&project_config, "[accounts]\ncodex = \"work\"\n").unwrap();
    let path = env.store().paths().workspace_record.clone();
    let before = std::fs::read(&path).unwrap();
    let output = succeeded(&room_accounts(&env, &["use", "--reset"]));
    assert_eq!(
        output.trim(),
        "this room already follows defaults (no pinned accounts)",
        "{output}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn room_account_reset_all_refuses_when_any_pinned_kind_fails_without_writing() {
    // Missing home on one of two pinned kinds leaves both pins intact.
    {
        let env = Env::new();
        let home = env.home_root.join("missing-home");
        succeeded(&accounts(&env, &["add", "claude", "team"]));
        succeeded(&accounts(
            &env,
            &["add", "codex", "work", "--home", home.to_str().unwrap()],
        ));
        trust_codex_account(&env, &home);
        succeeded(&accounts(&env, &["use", "--global", "claude", "team"]));
        succeeded(&accounts(&env, &["use", "--global", "codex", "work"]));
        env.record(&env.project_root);
        succeeded(&room_accounts(&env, &["use", "claude", "default"]));
        succeeded(&room_accounts(&env, &["use", "codex", "default"]));
        std::fs::remove_dir_all(&home).unwrap();
        let path = env.store().paths().workspace_record.clone();
        let before = std::fs::read(&path).unwrap();
        let error = failed(&room_accounts(&env, &["use", "--reset"]));
        assert!(
            error.contains("is not a directory; run `rimz accounts add codex work`")
                && !error.contains("untrusted"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let record = rimz::workspace::record::read(&path).unwrap();
        assert_eq!(
            serde_json::to_value(record).unwrap()["pins"],
            json!({"claude": "default", "codex": "default"})
        );
    }

    // Untrusted project account selection leaves both pins intact.
    {
        let env = Env::new();
        succeeded(&accounts(&env, &["add", "claude", "team"]));
        succeeded(&accounts(&env, &["add", "codex", "work"]));
        trust_codex_account(&env, &env.rimz_home().join("accounts/codex/work"));
        env.record(&env.project_root);
        succeeded(&room_accounts(&env, &["use", "claude", "team"]));
        succeeded(&room_accounts(&env, &["use", "codex", "default"]));
        let project_config = env.project_root.join(".rimz/config.toml");
        std::fs::create_dir_all(project_config.parent().unwrap()).unwrap();
        std::fs::write(&project_config, "[accounts]\ncodex = \"work\"\n").unwrap();
        let path = env.store().paths().workspace_record.clone();
        let before = std::fs::read(&path).unwrap();
        let error = failed(&room_accounts(&env, &["use", "--reset"]));
        assert!(
            error.contains("cannot reset this room's account")
                && error.contains("account:codex")
                && error.contains("rimz trust grant account:codex"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let record = rimz::workspace::record::read(&path).unwrap();
        assert_eq!(
            serde_json::to_value(record).unwrap()["pins"],
            json!({"claude": "team", "codex": "default"})
        );
    }

    // Unreadable machine config.toml refuses when a kind is pinned.
    {
        let env = Env::new();
        env.record(&env.project_root);
        succeeded(&room_accounts(&env, &["use", "claude", "default"]));
        let path = env.store().paths().workspace_record.clone();
        let before = std::fs::read(&path).unwrap();
        let config = env.rimz_home().join("config.toml");
        std::fs::write(&config, "[accounts.use\n").unwrap();
        let error = failed(&room_accounts(&env, &["use", "--reset"]));
        let config = config.display();
        assert!(
            error.contains("cannot reset this room's account")
                && error.contains(&format!(
                    "cannot resolve this room's account: cannot load {config} — the file has a TOML error"
                ))
                && error.contains(&format!(
                    "; correct {config}, then retry; `rimz config get` shows the strict error"
                ))
                && !error.contains("untrusted"),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn room_account_reset_all_refuses_outside_a_room_and_on_mismatched_root() {
    let env = Env::new();
    let outside = failed(&accounts(&env, &["use", "--reset"]));
    assert!(
        outside.contains(
            "`rimz accounts use --reset` unpins the running room it is run inside; run it inside one, or run `rimz accounts use --global <kind> default` to clear a machine default"
        ),
        "{outside}"
    );
    assert!(!outside.contains("pass --global"), "{outside}");

    env.record(&env.project_root);
    let other = env.home_root.join("other-room");
    std::fs::create_dir_all(&other).unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    let mismatched = failed(
        &hermetic(&env, &mut env.rimz())
            .envs(rimz::workspace::pin_env(
                &workspace.workspace_id,
                &workspace.project_root,
            ))
            .args([
                "--root",
                other.to_str().unwrap(),
                "accounts",
                "use",
                "--reset",
            ])
            .output()
            .unwrap(),
    );
    assert!(
        mismatched.contains("names another room; drop --root or run the command inside that room"),
        "{mismatched}"
    );
}

#[test]
fn room_account_reset_all_clears_default_pin_without_named_accounts_and_ignores_unpinned_errors() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    env.store()
        .switch_room_login(
            &workspace,
            &rimz::ids::AgentKind::new_unchecked("opencode"),
            &rimz::ids::LoginName::default_login(),
        )
        .unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[accounts.use]\ncodex = \"missing\"\n",
    )
    .unwrap();
    let reset = succeeded(&room_accounts(&env, &["use", "--reset"]));
    assert_eq!(
        reset.trim(),
        "this room now follows the provider default for opencode (`opencode@default`); new launches only; 0 running opencode agent(s) stay on opencode@default",
        "{reset}"
    );
    let record = rimz::workspace::record::read(&env.store().paths().workspace_record).unwrap();
    assert!(
        serde_json::to_value(record).unwrap().get("pins").is_none(),
        "orphan default pin is removed"
    );
}

#[test]
fn room_account_switch_changes_only_the_room_default() {
    let env = Env::new();
    succeeded(&accounts(&env, &["add", "claude", "work"]));
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    let config = env.rimz_home().join("config.toml");
    let switch_with = |flags: &[&str]| {
        env.rimz()
            .envs(rimz::workspace::pin_env(
                &workspace.workspace_id,
                &workspace.project_root,
            ))
            .args(["accounts", "use"])
            .args(flags)
            .args(["claude", "work"])
            .output()
            .unwrap()
    };
    let global = succeeded(&switch_with(&["--global"]));
    assert!(
        global.contains(
            "new rooms and rooms following the machine default now use claude account `claude@work`"
        ),
        "{global}"
    );
    assert!(
        rimz::workspace::record::read(&store.paths().workspace_record)
            .unwrap()
            .pins
            .is_empty()
    );
    let before = std::fs::read(&config).unwrap();
    let switch = || switch_with(&[]);
    let output = succeeded(&switch());
    assert!(output.contains("this room now launches claude on account `claude@work` (pinned, was machine default); new launches only; 0 running claude agent(s) stay on claude@work"), "{output}");
    assert_eq!(std::fs::read(&config).unwrap(), before);
    let record = rimz::workspace::record::read(&store.paths().workspace_record).unwrap();
    assert_eq!(
        record
            .pins
            .get(&rimz::ids::AgentKind::new_unchecked("claude"))
            .unwrap()
            .as_str(),
        "work"
    );
    assert_eq!(
        succeeded(&switch()).trim(),
        "this room already launches claude on `claude@work` (pinned)"
    );

    let claude_rows = |command: &mut std::process::Command| -> Vec<Value> {
        let output = hermetic(&env, command)
            .args(["accounts", "list", "--json"])
            .output()
            .unwrap();
        let rows: Value = serde_json::from_str(&succeeded(&output)).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .filter(|row| row["kind"] == "claude")
            .cloned()
            .collect()
    };
    let in_room = || {
        let mut command = env.rimz();
        command.envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ));
        claude_rows(&mut command)
    };
    let row = |rows: &[Value], name: &str| {
        rows.iter()
            .find(|row| row["account"] == format!("claude@{name}"))
            .cloned()
            .unwrap()
    };
    let rows = in_room();
    assert_eq!(row(&rows, "work")["active"], true);
    assert_eq!(row(&rows, "work")["active_source"], "pinned");
    assert_eq!(row(&rows, "work")["active_error"], Value::Null);
    assert_eq!(row(&rows, "default")["active_source"], Value::Null);
    assert_eq!(
        row(&rows, "work")["default_for"],
        json!(["this_room", "new_rooms"])
    );
    succeeded(&accounts(&env, &["use", "--global", "claude", "default"]));
    let rows = in_room();
    assert_eq!(row(&rows, "work")["active"], true);
    assert_eq!(row(&rows, "work")["default_for"], json!(["this_room"]));
    assert_eq!(row(&rows, "default")["active"], false);
    assert_eq!(row(&rows, "default")["default_for"], json!(["new_rooms"]));

    let elsewhere = env.home_root.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let rows = claude_rows(env.rimz().current_dir(&elsewhere));
    assert_eq!(row(&rows, "default")["active"], true);
    assert_eq!(row(&rows, "default")["active_source"], "provider");
    assert_eq!(row(&rows, "work")["active"], false);
    assert_eq!(row(&rows, "work")["default_for"], json!([]));
}

#[test]
fn room_account_switch_refuses_a_missing_home() {
    let env = Env::new();
    let home = env.home_root.join("missing-home");
    succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--home", home.to_str().unwrap()],
    ));
    std::fs::remove_dir_all(home).unwrap();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let output = env
        .rimz()
        .envs(rimz::workspace::pin_env(
            &workspace.workspace_id,
            &workspace.project_root,
        ))
        .args(["accounts", "use", "claude", "work"])
        .output()
        .unwrap();
    assert!(failed(&output).contains("rimz accounts add claude work"));
    assert!(
        rimz::workspace::record::read(&env.store().paths().workspace_record)
            .unwrap()
            .pins
            .is_empty()
    );
}

#[test]
fn room_account_switch_refuses_outside_a_room() {
    let env = Env::new();
    let output = accounts(&env, &["use", "claude", "default"]);
    assert!(failed(&output).contains(
        "`rimz accounts use` changes the running room it is run inside; run it inside one, or pass --global to set the machine default for new rooms"
    ));
}

#[test]
fn accounts_add_rejects_default_home_alias_without_declaring_it() {
    let env = Env::new();
    let native = env.home_root.join(".claude");
    let alias = env.home_root.join("alias");
    std::fs::create_dir(&native).unwrap();
    std::os::unix::fs::symlink(&native, &alias).unwrap();
    let error = failed(&accounts(
        &env,
        &["add", "claude", "al", "--home", alias.to_str().unwrap()],
    ));
    assert!(error.contains("provider's own home"), "{error}");
    let rows: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
    assert!(
        !rows
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["account"] == "claude@al")
    );
    assert_eq!(std::fs::read_dir(&native).unwrap().count(), 0);
}

#[test]
fn accounts_add_rejects_exported_named_homes_before_writing() {
    for (kind, key) in [("claude", "CLAUDE_CONFIG_DIR"), ("codex", "CODEX_HOME")] {
        let env = Env::new();
        let home = env.home_root.join("named");
        succeeded(&accounts(
            &env,
            &["add", kind, "work", "--home", home.to_str().unwrap()],
        ));
        let listed = || {
            let mut rows: Value =
                serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
            for row in rows.as_array_mut().unwrap() {
                if row["kind"] == "pi" {
                    assert!(row["probed_at"].is_string());
                }
                // A failed claude probe retries 10 s later, so under load any row's probe
                // time can move between two snapshots.
                if row["probed_at"].is_string() {
                    row["probed_at"] = json!("<probe time>");
                }
                // A confident probe stamps its answer with the same time.
                if row["login_at"].is_string() {
                    row["login_at"] = json!("<probe time>");
                }
            }
            rows
        };
        let before = listed();
        let alias = env.home_root.join("alias");
        std::os::unix::fs::symlink(&home, &alias).unwrap();
        for exported in [&home, &alias] {
            for name in ["work", "new"] {
                let proposed = env.home_root.join(name);
                let mut command = env.rimz();
                command
                    .env_remove("CODEX_HOME")
                    .env_remove("CLAUDE_CONFIG_DIR")
                    .env(key, exported)
                    .args(["accounts", "add", kind, name]);
                if name == "new" {
                    command.args(["--home", proposed.to_str().unwrap()]);
                }
                let error = failed(&command.output().unwrap());
                assert!(
                    error.contains(&format!("unset `{key}` before adding or updating accounts")),
                    "{error}"
                );
                assert!(error.contains("account `work`"), "{error}");
                assert!(
                    error.contains(&format!("env -u {key} rimz accounts add {kind} {name}")),
                    "{error}"
                );
                assert!(!proposed.exists());
                assert_eq!(listed(), before);
                assert!(!home.join(".rimz-aside").exists());
            }
        }
        let native = env.home_root.join(format!(".{kind}"));
        succeeded(
            &env.rimz()
                .env_remove("CODEX_HOME")
                .env_remove("CLAUDE_CONFIG_DIR")
                .env(key, native)
                .args(["accounts", "add", kind, "native-export"])
                .output()
                .unwrap(),
        );
    }
}

#[test]
fn pi_accounts_share_extensions_and_history_but_keep_logins_private() {
    let env = Env::new();
    let native = env.home_root.join(".pi/agent");
    std::fs::create_dir_all(&native).unwrap();
    let private = [
        "auth.json",
        "models-store.json",
        "mcp-auth.json",
        "oauth.json",
        "oauth.json.migrated",
        "mcp.log",
        "mcp.log.1",
        "crashes.json",
        "pi-debug.log",
        "pi-tui-debug.log",
        "pi-tui-crash.log",
        "auth.json.lock",
        "settings.json.tmp.123",
    ];
    for name in private {
        std::fs::write(native.join(name), "{}").unwrap();
    }
    let added = succeeded(
        &hermetic(&env, &mut env.rimz())
            .env_remove("RIMZ_PI_EXTENSION")
            .args(["accounts", "add", "pi", "work"])
            .output()
            .unwrap(),
    );
    let home = env.rimz_home().join("accounts/pi/work");
    for name in ["extensions", "sessions"] {
        assert!(home.join(name).is_symlink(), "{name}: {added}");
        assert!(native.join(name).is_dir(), "{name}: {added}");
        assert_eq!(
            home.join(name).canonicalize().unwrap(),
            native.join(name).canonicalize().unwrap(),
        );
    }
    assert!(native.join("extensions/rimz.ts").is_file(), "{added}");
    for name in private {
        assert!(!home.join(name).exists(), "{name} must stay private");
        assert_eq!(std::fs::read_to_string(native.join(name)).unwrap(), "{}");
    }
    assert_eq!(
        added,
        format!(
            "✓ pi account work created at ~/rimz-home/accounts/pi/work\n  shares sessions, history, and settings with ~/.pi/agent\n  RimZ hooks installed\n\nFinish setup: log in when pi starts.\n  PI_CODING_AGENT_DIR={} pi\n",
            home.display(),
        )
    );
    let selected = succeeded(&accounts(&env, &["use", "--global", "pi", "work"]));
    assert!(selected.contains("pi@work"), "{selected}");
    succeeded(&accounts(&env, &["remove", "pi", "work"]));
    let config = std::fs::read_to_string(env.rimz_home().join("config.toml")).unwrap();
    let parsed: toml::Table = toml::from_str(&config).unwrap();
    assert!(parsed["accounts"].get("pi").is_none(), "{config}");
    assert!(home.join("extensions/rimz.ts").is_file());
}

#[test]
fn pi_standalone_accounts_link_settings_and_packages_not_sessions_or_caches() {
    let env = Env::new();
    let native = env.home_root.join(".pi/agent");
    std::fs::create_dir_all(&native).unwrap();
    let files = [
        "settings.json",
        "models.json",
        "mcp.json",
        "keybindings.json",
        "trust.json",
        "AGENTS.md",
        "CLAUDE.md",
        "SYSTEM.md",
        "APPEND_SYSTEM.md",
    ];
    for name in files {
        std::fs::write(native.join(name), "{}").unwrap();
    }
    for name in ["sessions", "bin", "tmp"] {
        std::fs::create_dir(native.join(name)).unwrap();
    }
    let added = succeeded(
        &hermetic(&env, &mut env.rimz())
            .env_remove("RIMZ_PI_EXTENSION")
            .args(["accounts", "add", "pi", "solo", "--history", "standalone"])
            .output()
            .unwrap(),
    );
    let home = env.rimz_home().join("accounts/pi/solo");
    for name in files
        .into_iter()
        .chain(["extensions", "skills", "prompts", "themes", "npm", "git"])
    {
        assert!(home.join(name).is_symlink(), "{name}: {added}");
        assert_eq!(
            home.join(name).canonicalize().unwrap(),
            native.join(name).canonicalize().unwrap(),
        );
    }
    for name in ["sessions", "bin", "tmp"] {
        assert!(!home.join(name).exists(), "{name} is not shared: {added}");
    }
    assert!(native.join("extensions/rimz.ts").is_file(), "{added}");
}

#[test]
fn grok_accounts_stay_standalone_and_share_settings_without_credentials_or_daemon() {
    let env = Env::new();
    crate::common::write_path_shim(&provider_bin(&env), "grok", "echo 'grok 2.0.6'");
    let native = env.home_root.join(".grok");
    std::fs::create_dir_all(&native).unwrap();
    let original_config =
        "# shared\n[ui.status_line]\ntype = \"command\"\ncommand = \"user-line\"\n";
    std::fs::write(native.join("config.toml"), original_config).unwrap();
    for file in [
        "hooks-paths",
        "trusted_folders.toml",
        "keybindings.toml",
        "sandbox.toml",
    ] {
        std::fs::write(native.join(file), "# shared\n").unwrap();
    }
    let private_files = [
        "auth.json",
        "mcp_credentials.json",
        "managed_config.toml",
        "requirements.toml",
        "worktrees.db",
        "worktrees.db-shm",
        "worktrees.db-wal",
        "models_cache.json",
        "version.json",
    ];
    for name in private_files {
        std::fs::write(native.join(name), "{}").unwrap();
    }
    std::fs::create_dir_all(native.join("agent-host/sessions/native-s1")).unwrap();
    std::fs::create_dir_all(native.join("daemon")).unwrap();
    std::fs::write(native.join("unlisted.txt"), "native-only").unwrap();

    let added = succeeded(&accounts(&env, &["add", "grok", "work"]));
    let home = env.rimz_home().join("accounts/grok/work");
    for name in [
        "config.toml",
        "hooks-paths",
        "trusted_folders.toml",
        "keybindings.toml",
        "sandbox.toml",
        "hooks",
        "skills",
        "commands",
        "rules",
    ] {
        assert!(home.join(name).is_symlink(), "{name}: {added}");
        assert_eq!(
            home.join(name).canonicalize().unwrap(),
            native.join(name).canonicalize().unwrap(),
            "{name}"
        );
    }
    assert!(native.join("hooks/rimz.json").is_file(), "{added}");
    assert!(home.join("hooks/rimz.json").is_file(), "{added}");
    let shared_config = std::fs::read_to_string(native.join("config.toml")).unwrap();
    assert!(
        shared_config.contains("rimz statusline feed --source grok"),
        "{shared_config}"
    );
    let record = env.rimz_home().join("grok-statusline.toml");
    let displaced = std::fs::read_to_string(&record).unwrap();
    assert!(displaced.contains("command = \"user-line\""), "{displaced}");
    assert!(!home.join("rimz-statusline.toml").exists());
    for name in private_files
        .into_iter()
        .chain(["agent-host", "daemon", "unlisted.txt"])
    {
        assert!(!home.join(name).exists(), "{name} must stay private");
    }
    assert_eq!(
        added,
        format!(
            "✓ grok account work created at ~/rimz-home/accounts/grok/work\n  shares settings with ~/.grok; keeps its own sessions and history\n  RimZ hooks installed\n\nFinish setup: log in when grok starts.\n  GROK_HOME={} grok\n",
            home.display(),
        )
    );

    // JSON listing reports standalone history and a separate pool even without `history =
    // "standalone"`.
    let listed: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
    let work = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["account"] == "grok@work")
        .expect("grok@work row");
    assert_eq!(work["history"], "standalone", "{work}");
    assert_eq!(work["pool"], "grok@work", "{work}");

    // Human overview renders Grok with both default and work and standalone SPEND 7d column.
    let overview = succeeded(&accounts(&env, &[]));
    assert!(overview.contains("Grok"), "{overview}");
    assert!(overview.contains("work"), "{overview}");
    assert!(overview.contains("SPEND 7d"), "{overview}");

    let selected = succeeded(&accounts(&env, &["use", "--global", "grok", "work"]));
    assert!(selected.contains("grok@work"), "{selected}");
    succeeded(&accounts(&env, &["remove", "grok", "work"]));
    let config = std::fs::read_to_string(env.rimz_home().join("config.toml")).unwrap();
    let parsed: toml::Table = toml::from_str(&config).unwrap();
    assert!(parsed["accounts"].get("grok").is_none(), "{config}");

    succeeded(
        &hermetic(&env, &mut env.rimz())
            .args(["hooks", "uninstall", "grok"])
            .output()
            .unwrap(),
    );
    assert!(home.join("config.toml").is_symlink());
    assert_eq!(
        std::fs::read_to_string(home.join("config.toml")).unwrap(),
        original_config
    );
    assert!(!record.exists());
}

#[test]
fn accounts_add_creates_a_hooked_home_and_remove_forgets_only_the_entry() {
    let env = Env::new();
    let home = env.home_root.join("claude work");
    let home_arg = home.display().to_string();

    let added = succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--home", &home_arg],
    ));
    assert!(home.join("settings.json").is_file(), "{added}");
    let target = env.home_root.join(".claude/settings.json");
    assert!(home.join("settings.json").is_symlink(), "{added}");
    assert_eq!(
        std::fs::read_link(home.join("settings.json")).unwrap(),
        Path::new("../.claude/settings.json")
    );
    assert!(std::fs::read_to_string(&target).unwrap().contains("rimz"));
    assert_eq!(
        added,
        format!(
            "✓ claude account work created at ~/claude work\n  shares sessions, history, and settings with ~/.claude\n  RimZ hooks installed\n\nFinish setup: log in when claude starts.\n  CLAUDE_CONFIG_DIR='{home_arg}' claude\n"
        )
    );
    let rerun = succeeded(&accounts(&env, &["add", "claude", "work"]));
    assert_eq!(
        rerun,
        "✓ claude account work at ~/claude work\n  shares sessions, history, and settings with ~/.claude\n  RimZ hooks installed\n"
    );
    assert_eq!(
        std::fs::read_link(home.join("settings.json")).unwrap(),
        Path::new("../.claude/settings.json")
    );
    let moved = failed(&accounts(
        &env,
        &["add", "claude", "work", "--home", "/elsewhere"],
    ));
    assert!(moved.contains("already lives at"), "{moved}");
    assert!(failed(&accounts(&env, &["add", "claude", "default"])).contains("needs no declaring"));
    assert!(failed(&accounts(&env, &["add", "kimi", "work"])).contains("claude, codex"));

    let listed: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).expect("json");
    let work = listed
        .as_array()
        .expect("rows")
        .iter()
        .find(|row| row["kind"] == "claude" && row["account"] == "claude@work")
        .expect("work row");
    assert_eq!(
        work,
        &json!({
            "kind": "claude",
            "account": "claude@work",
            "home": home_arg,
            "history": "shared",
            "label": null,
            "machine_default": false,
            "status": "login_unknown",
            "login": "unavailable",
            "login_at": null,
            "entitlement": "ok",
            "active": false,
            "active_source": null,
            "active_error": null,
            "default_for": [],
            "agents": 0,
            "agent_states": {"running": 0, "waiting": 0, "idle": 0, "hibernated": 0},
            "awake_agents": [],
            "auto_redeem": {
                "level": "rescue",
                "min_gain_secs": 259200,
                "spend_order": "credits_first"
            },
            "windows": [],
            "window_readings": {"5h": null, "7d": null},
            "quota_week": null,
            "metered": null,
            "spend_step": "subscription",
            "pool": "claude@default",
            "product_name": "Claude · work",
            "probed_at": work["probed_at"],
            "probe_error": work["probe_error"],
            "plan": null,
            "plan_label": null,
            "plan_key": null,
            "capacity": null,
            "account_id": null,
            "sub_provider": null,
            "account_scope": null,
            "version": null,
            "spending": null,
            "day_budget": null,
            "month_budget": null
        })
    );

    let detail: Value = serde_json::from_str(&succeeded(&accounts(
        &env,
        &["show", "claude@work", "--json"],
    )))
    .unwrap();
    assert_eq!(detail.as_array().unwrap().len(), 1);
    assert_eq!(detail[0]["account"], "claude@work");
    assert_eq!(detail[0]["home"], home_arg);
    let kind: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["show", "claude", "--json"]))).unwrap();
    assert_eq!(kind.as_array().unwrap().len(), 2);
    let missing = failed(&accounts(&env, &["show", "claude@missing"]));
    assert!(
        missing.contains("no claude account `missing`; configured: default, work"),
        "{missing}"
    );

    let removed = succeeded(&accounts(&env, &["remove", "claude", "work"]));
    assert!(removed.contains("stay on disk"), "{removed}");
    assert!(home.join("settings.json").is_file());
    let again = succeeded(&accounts(&env, &["remove", "claude", "work"]));
    assert!(again.contains("nothing to remove"), "{again}");
    let started = env
        .rimz()
        .args(["start", "--account", "claude=work"])
        .output()
        .expect("run rimz start");
    assert!(failed(&started).contains("run `rimz accounts add claude work`"));
}

/// The one timestamp directory under an account home's set-aside root.
fn aside(home: &std::path::Path) -> std::path::PathBuf {
    let mut stamps = std::fs::read_dir(home.join(".rimz-aside"))
        .expect("set-aside root")
        .map(|entry| entry.unwrap().path());
    let stamp = stamps.next().expect("one set-aside directory");
    assert_eq!(stamps.next(), None);
    stamp
}

#[test]
fn accounts_add_shares_everything_but_credentials_and_sets_conflicts_aside() {
    let env = Env::new();
    let home = env.home_root.join("adopted");
    let native = env.home_root.join(".claude");
    std::fs::create_dir_all(native.join("projects")).unwrap();
    std::fs::create_dir_all(home.join("todos")).unwrap();
    std::fs::write(native.join("settings.json"), "{}").unwrap();
    std::fs::write(native.join(".credentials.json"), "default").unwrap();
    let settings = home.join("settings.json");
    let original = "{\"model\":\"mine\"}";
    std::fs::write(&settings, original).unwrap();
    std::fs::write(home.join(".credentials.json"), "work").unwrap();
    std::fs::write(home.join("todos/one"), "mine").unwrap();
    std::fs::create_dir_all(home.join("projects/repo")).unwrap();
    std::fs::write(home.join("projects/repo/session.jsonl"), "old").unwrap();
    let added = succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--home", home.to_str().unwrap()],
    ));
    let kept = aside(&home).join("settings.json");
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), original);
    assert_eq!(
        std::fs::read_link(&settings).unwrap(),
        Path::new("../.claude/settings.json")
    );
    assert!(
        added.contains(&format!(
            "moved {} aside to {}",
            settings.display(),
            kept.display()
        )),
        "{added}"
    );
    for name in ["projects", "todos"] {
        assert_eq!(
            std::fs::read_link(home.join(name)).unwrap(),
            Path::new("../.claude").join(name)
        );
    }
    assert_eq!(
        std::fs::read_to_string(native.join("todos/one")).unwrap(),
        "mine"
    );
    // No room is live, so the account's own history directory moves aside.
    assert_eq!(
        std::fs::read_to_string(aside(&home).join("projects/repo/session.jsonl")).unwrap(),
        "old"
    );
    assert!(!home.join(".credentials.json").is_symlink());
    assert_eq!(
        std::fs::read_to_string(home.join(".credentials.json")).unwrap(),
        "work"
    );
    assert_eq!(
        std::fs::read_to_string(native.join(".credentials.json")).unwrap(),
        "default"
    );

    let standalone = succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--history", "standalone"],
    ));
    assert!(standalone.contains("unlinked from"), "{standalone}");
    for name in ["projects", "todos"] {
        assert!(!home.join(name).exists(), "{standalone}");
        assert!(native.join(name).is_dir(), "{standalone}");
    }
    assert!(settings.is_symlink());
    succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--history", "shared"],
    ));
    assert_eq!(
        std::fs::read_link(home.join("projects")).unwrap(),
        Path::new("../.claude/projects")
    );
}

#[test]
fn accounts_add_history_writes_only_that_field() {
    let env = Env::new();
    let config = env.rimz_home().join("config.toml");
    let home = env.home_root.join("work-home");
    let listed = |name: &str| -> serde_json::Value {
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
        rows.into_iter()
            .find(|row| row["kind"] == "claude" && row["account"] == format!("claude@{name}"))
            .unwrap_or_else(|| panic!("no claude row `{name}`"))["history"]
            .clone()
    };

    succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--home", home.to_str().unwrap()],
    ));
    let declared = std::fs::read_to_string(&config).unwrap();
    assert!(!declared.contains("\nhistory = "), "{declared}");
    assert_eq!(listed("work"), "shared");
    assert_eq!(listed("default"), serde_json::Value::Null);

    succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--history", "standalone"],
    ));
    let home_line = format!("home = \"{}\"\n", home.display());
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        declared.replace(
            &home_line,
            &format!("{home_line}history = \"standalone\"\n")
        )
    );
    assert_eq!(listed("work"), "standalone");

    succeeded(&accounts(&env, &["add", "claude", "work"]));
    assert_eq!(
        listed("work"),
        "standalone",
        "a rerun leaves the mode alone"
    );

    succeeded(&accounts(
        &env,
        &["add", "claude", "solo", "--history", "standalone"],
    ));
    assert_eq!(listed("solo"), "standalone");
    let error = failed(&accounts(
        &env,
        &["add", "claude", "other", "--history", "mine"],
    ));
    assert!(
        error.contains("shared") && error.contains("standalone"),
        "{error}"
    );
}

#[test]
fn accounts_add_inline_history_updates_config_and_links() {
    for (kind, history_dirs) in [
        ("claude", &["projects"][..]),
        ("codex", &["sessions", "archived_sessions"][..]),
    ] {
        let env = Env::new();
        succeeded(&accounts(&env, &["add", kind, "team-1"]));
        let config = env.rimz_home().join("config.toml");
        let home = env.rimz_home().join("accounts").join(kind).join("team-1");
        let seed = format!(
            "[accounts.{kind}]\nteam-2 = {{}}\n# team one\nteam-1 = {{ history = \"shared\" }}   # hand\n"
        );
        std::fs::write(&config, seed).unwrap();
        for entry in history_dirs {
            assert!(
                home.join(entry).is_symlink(),
                "missing shared {kind} {entry}"
            );
        }
        let args = ["add", kind, "team-1", "--history", "standalone"];
        let output = accounts(&env, &args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected = format!(
            "[accounts.{kind}]\nteam-2 = {{}}\n\n# team one\n[accounts.{kind}.team-1]   # hand\nhistory = \"standalone\"\n"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), expected);
        let rows: Value =
            serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == format!("{kind}@team-1"))
            .unwrap();
        assert_eq!(row["history"], "standalone");
        for entry in history_dirs {
            assert!(
                std::fs::symlink_metadata(home.join(entry)).is_err(),
                "{kind} {entry} was not unlinked"
            );
        }
        succeeded(&accounts(&env, &args));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), expected);
    }
}

#[test]
fn accounts_add_inline_label_sets_and_clears_the_field() {
    let env = Env::new();
    let config = env.rimz_home().join("config.toml");
    for (name, fields, label, expected_fields) in [
        (
            "team-1",
            "history = \"shared\"",
            "work",
            "history = \"shared\"\nlabel = \"work\"\n",
        ),
        ("team-2", "label = \"work\"", "", ""),
    ] {
        std::fs::write(
            &config,
            format!("[accounts.codex]\n# account\n{name} = {{ {fields} }} # hand\n"),
        )
        .unwrap();
        let output = accounts(&env, &["add", "codex", name, "--label", label]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            format!(
                "[accounts.codex]\n\n# account\n[accounts.codex.{name}] # hand\n{expected_fields}"
            )
        );
        let rows: Value =
            serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
        assert!(
            rows.as_array()
                .unwrap()
                .iter()
                .any(|row| row["account"] == format!("codex@{name}")),
            "{rows}"
        );
    }
}

#[test]
fn accounts_add_rejected_config_edit_keeps_history_links() {
    let env = Env::new();
    succeeded(&accounts(&env, &["add", "claude", "work"]));
    let config = env.rimz_home().join("config.toml");
    let home = env.rimz_home().join("accounts/claude/work");
    let history = home.join("projects");
    let target = std::fs::read_link(&history).unwrap();
    let seed = "[accounts.claude.work]\n[agents.commands]\n'bad/name' = 'echo invalid'\n";
    std::fs::write(&config, seed).unwrap();
    succeeded(&accounts(&env, &["list", "--json"]));
    let output = accounts(&env, &["add", "claude", "work", "--history", "standalone"]);
    assert_eq!(output.status.code(), Some(1));
    let error = failed(&output);
    assert!(error.contains("invalid command name `bad/name`"), "{error}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), seed);
    assert!(
        history.is_symlink(),
        "a rejected edit must not unlink shared history: {error}"
    );
    assert_eq!(std::fs::read_link(&history).unwrap(), target);
}

#[test]
fn accounts_add_rejected_config_edit_never_creates_a_home() {
    for label in ["work", ""] {
        let env = Env::new();
        let config = env.rimz_home().join("config.toml");
        let home = env.rimz_home().join("accounts/codex/team-1");
        let seed = "[accounts.codex.team-1]\nlabel = 'work'\n[agents.commands]\n'bad/name' = 'echo invalid'\n";
        std::fs::write(&config, seed).unwrap();
        succeeded(&accounts(&env, &["list", "--json"]));
        assert!(!home.exists());
        let output = accounts(&env, &["add", "codex", "team-1", "--label", label]);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), seed);
        assert!(
            !home.exists(),
            "a rejected label edit must not create the home"
        );
    }
}

#[test]
fn accounts_add_label_sets_rewrites_preserves_and_clears_only_the_label() {
    let env = Env::new();
    let config = env.rimz_home().join("config.toml");
    let home = env.home_root.join("work-home");
    succeeded(&accounts(
        &env,
        &[
            "add",
            "claude",
            "team-1",
            "--home",
            home.to_str().unwrap(),
            "--history",
            "standalone",
            "--label",
            "work",
        ],
    ));
    let declared = std::fs::read_to_string(&config).unwrap();
    assert!(declared.contains("label = \"work\""), "{declared}");
    let commented = declared.replace("label = \"work\"", "label = \"work\" # display only");
    std::fs::write(&config, &commented).unwrap();
    succeeded(&accounts(
        &env,
        &["add", "claude", "team-1", "--label", "personal"],
    ));
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        commented.replace("label = \"work\"", "label = \"personal\"")
    );
    let labelled = std::fs::read_to_string(&config).unwrap();
    succeeded(&accounts(&env, &["add", "claude", "team-1"]));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), labelled);
    succeeded(&accounts(&env, &["add", "claude", "team-1", "--label", ""]));
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        declared.replace("label = \"work\"\n", "")
    );
}

#[test]
fn accounts_add_invalid_label_never_writes_or_creates_a_home() {
    let env = Env::new();
    let config = env.rimz_home().join("config.toml");
    std::fs::write(&config, "# machine\n").unwrap();
    let home = env.home_root.join("work-home");
    for (label, rule) in [
        (" work", "leading or trailing whitespace"),
        ("work ", "leading or trailing whitespace"),
        ("wo\nrk", "control characters"),
        ("\n", "control characters"),
        (&"界".repeat(17), "at most 32 columns wide"),
        (&"x".repeat(33), "at most 32 columns wide"),
        ("\u{200b}", "empty"),
    ] {
        let error = failed(&accounts(
            &env,
            &[
                "add",
                "codex",
                "team-1",
                "--home",
                home.to_str().unwrap(),
                "--label",
                label,
            ],
        ));
        assert!(error.contains(rule), "{error}");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "# machine\n");
        assert!(!home.exists());
    }
}

#[test]
fn accounts_invalid_label_warns_but_keeps_the_named_account() {
    let env = Env::new();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[accounts.codex.team-1]\nhome = '{}'\nlabel = '{}'\n",
            env.home_root.join("team-1").display(),
            "界".repeat(17)
        ),
    )
    .unwrap();
    for args in [
        &["list", "--json"][..],
        &["show", "codex@team-1", "--json"][..],
    ] {
        let output = accounts(&env, args);
        let warning = String::from_utf8_lossy(&output.stderr);
        for text in [
            "rimz: warning:",
            "accounts.codex.team-1.label",
            "at most 32 columns wide",
            "name instead",
            "rimz accounts add codex team-1 --label",
            "--label ''",
        ] {
            assert!(warning.contains(text), "{warning}");
        }
        let rows: Value = serde_json::from_str(&succeeded(&output)).unwrap();
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == "codex@team-1")
            .unwrap();
        assert_eq!(row.get("label"), Some(&Value::Null));
        assert_eq!(row["product_name"], "Codex · team-1");
    }
}

#[cfg(unix)]
#[test]
fn accounts_add_history_keeps_the_declared_mode_when_the_switch_is_refused() {
    let env = Env::new();
    let config = env.rimz_home().join("config.toml");
    let home = env.home_root.join("work-home");
    let native = env.home_root.join(".claude");
    succeeded(&accounts(
        &env,
        &[
            "add",
            "claude",
            "work",
            "--home",
            home.to_str().unwrap(),
            "--history",
            "standalone",
        ],
    ));
    let declared = std::fs::read_to_string(&config).unwrap();
    assert!(declared.contains("history = \"standalone\""), "{declared}");

    // Sharing must set the account's own `projects` aside, which a file in
    // the aside directory's place prevents (for root too, unlike a mode).
    std::fs::create_dir_all(home.join("projects")).unwrap();
    std::fs::create_dir_all(native.join("projects")).unwrap();
    std::fs::write(home.join(".rimz-aside"), "").unwrap();
    let refused = accounts(
        &env,
        &[
            "add",
            "claude",
            "work",
            "--history",
            "shared",
            "--label",
            "work",
        ],
    );

    let error = failed(&refused);
    assert!(error.contains("cannot link"), "{error}");
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        declared,
        "a refused switch leaves the config as it was"
    );
    assert!(home.join("projects").is_dir() && !home.join("projects").is_symlink());
}

#[test]
fn accounts_remove_warns_only_for_rooms_pinning_the_account() {
    let env = Env::new();
    succeeded(&accounts(&env, &["add", "claude", "work"]));
    env.record(&env.project_root);
    succeeded(&room_accounts(&env, &["use", "claude", "work"]));

    let following_root = env.home_root.join("following");
    env.record(&following_root);
    let project_config = following_root.join(".rimz/config.toml");
    std::fs::create_dir_all(project_config.parent().unwrap()).unwrap();
    std::fs::write(project_config, "[accounts]\nclaude = \"work\"\n").unwrap();
    succeeded(
        &hermetic(&env, &mut env.rimz())
            .current_dir(&following_root)
            .args(["trust", "grant"])
            .output()
            .unwrap(),
    );
    let listed: Value = serde_json::from_str(&succeeded(
        &hermetic(&env, &mut env.rimz())
            .current_dir(&following_root)
            .args(["accounts", "list", "--json"])
            .output()
            .unwrap(),
    ))
    .unwrap();
    let work = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "claude" && row["account"] == "claude@work")
        .unwrap();
    assert_eq!(work["active"], true);
    assert_eq!(work["active_source"], "project");
    assert_eq!(work["default_for"], json!(["this_project"]));

    let pinned = env.resolve_workspace(&env.project_root);
    let following = env.resolve_workspace(&following_root);
    let removed = succeeded(
        &hermetic(&env, &mut env.rimz())
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("remove.trace"))
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!(
                    "{} [Created 1m ago]\n{} [Created 1m ago]\n",
                    pinned.session_name, following.session_name
                ),
            )
            .args(["accounts", "remove", "claude", "work"])
            .output()
            .unwrap(),
    );
    assert!(
        removed.contains(&format!("warning: room {} pins it", pinned.session_name)),
        "{removed}"
    );
    assert!(!removed.contains(&following.session_name), "{removed}");
}

#[test]
fn machine_account_switch_and_removal_preserve_declared_accounts() {
    let env = Env::new();
    crate::common::write_path_shim(&provider_bin(&env), "kimi", "echo 'kimi, version 2.1.1'");
    succeeded(
        &hermetic(&env, &mut env.rimz())
            .args(["hooks", "install", "kimi"])
            .output()
            .unwrap(),
    );
    let kimi_creds = env.home_root.join(".kimi-code/credentials");
    std::fs::create_dir_all(&kimi_creds).unwrap();
    std::fs::write(
        kimi_creds.join("kimi-code.json"),
        r#"{"access_token":"fixture","refresh_token":"fixture"}"#,
    )
    .unwrap();
    let missing = failed(&accounts(&env, &["use", "--global", "codex", "missing"]));
    assert!(
        missing.contains("rimz accounts add codex missing"),
        "{missing}"
    );
    succeeded(&accounts(&env, &["add", "claude", "work"]));
    let used = succeeded(&accounts(&env, &["use", "--global", "claude", "work"]));
    assert!(
        used.contains("new launches only; 0 running claude agent(s) stay on claude@default"),
        "{used}"
    );
    assert!(
        used.contains("new rooms and rooms following the machine default")
            && used.contains("no live room follows it for claude")
            && used.contains("`rimz accounts use --reset claude`"),
        "{used}"
    );
    let listed: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
    let work = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["account"] == "claude@work")
        .unwrap();
    assert_eq!(work["machine_default"], true);
    assert_eq!(work["active_source"], "machine");
    let removed = succeeded(&accounts(&env, &["remove", "claude", "work"]));
    assert!(
        removed.contains("new rooms") && removed.contains("default"),
        "{removed}"
    );
    let listed: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
    let native = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "claude" && row["account"] == "claude@default")
        .unwrap();
    assert_eq!(native["machine_default"], true);
    succeeded(&accounts(&env, &["use", "--global", "claude", "default"]));

    // A hand-set entry for a kind without named accounts is cleared by the
    // fix its refusal names.
    let set = env
        .rimz()
        .args(["config", "set", "accounts.use.kimi", "work"])
        .output()
        .expect("run rimz config set");
    succeeded(&set);
    let human = succeeded(&accounts(&env, &["show", "kimi"]));
    assert!(
        human
            .lines()
            .any(|line| line.contains("kimi@work") && line.contains("unavailable")),
        "undeclared selections keep the installed kind's setup state: {human}"
    );
    succeeded(&accounts(&env, &["use", "--global", "kimi", "default"]));
    let listed: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
    let kimi: Vec<_> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "kimi")
        .collect();
    assert_eq!(kimi.len(), 1, "{listed}");
    assert_eq!(kimi[0]["account"], "kimi@default");
    assert!(kimi[0].get("problem").is_none(), "{listed}");
}

#[test]
fn a_broken_project_config_warns_and_marks_no_account() {
    let env = Env::new();
    let project = env.project_root.join(".rimz");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("config.toml"), "[accounts").unwrap();
    for args in [
        &["accounts", "list", "--json"][..],
        &["accounts", "show", "claude", "--json"][..],
    ] {
        let output = hermetic(&env, &mut env.rimz())
            .args(args)
            .output()
            .expect("run rimz");
        let rows: Value = serde_json::from_str(&succeeded(&output)).expect("json rows");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr
                .lines()
                .filter(|line| line.contains("warning") && line.contains("config.toml"))
                .count(),
            1,
            "{args:?}: {stderr}"
        );
        assert!(stderr.contains("config.toml"), "{args:?}: {stderr}");
        let rows = rows.as_array().unwrap();
        let claude_default = rows
            .iter()
            .find(|row| row["kind"] == "claude" && row["account"] == "claude@default")
            .unwrap_or_else(|| panic!("{args:?}: no claude default row in {rows:?}"));
        assert_eq!(
            claude_default["active"], true,
            "{args:?}: ungranted provider stays active under T10: {rows:?}"
        );
        assert_eq!(
            claude_default["default_for"],
            json!(["new_rooms"]),
            "{args:?}: machine scopes stay"
        );
    }
}

/// A fake `claude` whose `auth status` answers from a file the test rewrites,
/// and logs each probe.
#[cfg(unix)]
fn write_fake_claude(env: &Env) -> (std::path::PathBuf, std::path::PathBuf) {
    let answer = env.home_root.join("claude-auth");
    let log = env.home_root.join("claude-probes");
    crate::common::write_path_shim(
        &provider_bin(env),
        "claude",
        &format!(
            "case \"$*\" in\n  \"auth status\") echo probe >> '{log}'; if [ -f \"${{CLAUDE_CONFIG_DIR:-}}/claude-auth\" ]; then . \"$CLAUDE_CONFIG_DIR/claude-auth\"; else . '{answer}'; fi;;\n  *) echo 0.0.0;;\nesac",
            log = log.display(),
            answer = answer.display()
        ),
    );
    (answer, log)
}

#[cfg(unix)]
#[test]
fn console_login_ignores_a_cached_lapse_but_setup_token_keeps_it() {
    let env = Env::new();
    let (answer, _) = write_fake_claude(&env);
    std::fs::write(answer, "echo '{\"loggedIn\":false}'\n").unwrap();
    for name in ["console", "setup"] {
        let home = env.home_root.join(name);
        succeeded(&accounts(
            &env,
            &["add", "claude", name, "--home", home.to_str().unwrap()],
        ));
        std::fs::write(home.join(".credentials.json"), "{}").unwrap();
        std::fs::write(
            home.join("claude-auth"),
            "echo '{\"loggedIn\":true,\"authMethod\":\"oauth_token\",\"apiProvider\":\"firstParty\"}'\n",
        )
        .unwrap();
        if name == "setup" {
            let settings = home.join("settings.json");
            let mut body: Value =
                serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
            body["env"] = json!({"CLAUDE_CODE_OAUTH_TOKEN":"synthetic"});
            std::fs::remove_file(&settings).unwrap();
            std::fs::write(settings, body.to_string()).unwrap();
        }
    }
    let store = env.home_root.join("anthropic");
    std::fs::create_dir_all(store.join("configs")).unwrap();
    std::fs::create_dir_all(store.join("credentials")).unwrap();
    std::fs::write(
        store.join("configs/default.json"),
        r#"{"authentication":{"type":"user_oauth"}}"#,
    )
    .unwrap();
    std::fs::write(store.join("credentials/default.json"), "synthetic").unwrap();
    let entry = json!({
        "observed_at_ms":1,"ok":true,"entitlement":{"lapsed":{"since_ms":1}},
        "extra_credits":{"known":{"used_usd":7.0,"remaining_usd":43.0,"limit_usd":50.0}}
    });
    let runtime = env.runtime_paths();
    runtime.ensure_dirs().unwrap();
    let credits_path = runtime.shared_credits_path();
    std::fs::write(
        &credits_path,
        json!({"refreshed_at_ms":1,"logins":{
            "claude@console":entry,"claude@setup":entry
        }})
        .to_string(),
    )
    .unwrap();
    for args in [
        &["list", "--json"][..],
        &["show", "claude@console", "--json"][..],
    ] {
        let rows: Value = serde_json::from_str(&succeeded(&accounts(&env, args))).unwrap();
        let console = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == "claude@console")
            .unwrap();
        assert_eq!(console["metered"], false, "{console}");
        assert_eq!(console["entitlement"], "ok", "{console}");
        assert_eq!(console["status"], "ready", "{console}");
        assert!(console.get("problem").is_none(), "{console}");
        assert!(console["windows"].as_array().unwrap().is_empty());
        assert!(console["extra_credits"]["known"]["remaining_usd"].is_null());
        if args[0] == "list" {
            let setup = rows
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["account"] == "claude@setup")
                .unwrap();
            assert_eq!(setup["metered"], true, "{setup}");
            assert_eq!(setup["entitlement"], entry["entitlement"], "{setup}");
            assert!(
                setup["problem"].as_str().unwrap().contains("plan lapsed"),
                "{setup}"
            );
        }
    }
    let text = succeeded(&accounts(&env, &[]));
    let row = text.lines().find(|line| line.contains("console")).unwrap();
    assert!(
        !row.contains("lapsed") && !row.contains("never read"),
        "{text}"
    );
    let show = succeeded(&accounts(&env, &["show", "claude@console"]));
    assert!(
        show.contains("no limit") && !show.contains("lapsed"),
        "{show}"
    );
    let credits: Value = serde_json::from_slice(&std::fs::read(credits_path).unwrap()).unwrap();
    assert_eq!(
        credits["logins"]["claude@console"]["entitlement"],
        entry["entitlement"]
    );
}

#[cfg(unix)]
#[test]
fn live_profile_corrects_only_its_owner_and_obeys_cache_refresh_failure_and_offline() {
    let env = Env::new();
    let (answer, _) = write_fake_claude(&env);
    std::fs::write(answer, "echo '{\"loggedIn\":false}'\n").unwrap();
    for name in ["work", "other"] {
        let home = env.home_root.join(name);
        succeeded(&accounts(
            &env,
            &["add", "claude", name, "--home", home.to_str().unwrap()],
        ));
        std::fs::write(
            home.join(".credentials.json"),
            json!({"claudeAiOauth": {
                "accessToken": format!("synthetic-{name}"),
                "expiresAt": 4102444800000_u64,
                "scopes": ["user:profile"],
                "subscriptionType": "max", "rateLimitTier": "default_claude_max_5x"
            }})
            .to_string(),
        )
        .unwrap();
        let auth = json!({
            "loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max",
            "email":format!("{name}@example.test"),
            "orgId":"00000000-0000-0000-0000-000000000001"
        });
        std::fs::write(
            home.join("claude-auth"),
            format!("printf '%s\\n' '{auth}'\n"),
        )
        .unwrap();
    }
    let reset = (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1)).to_string();
    let usage = json!({
        "five_hour":{"utilization":37,"resets_at":reset},
        "extra_usage":{"is_enabled":true,"used_credits":250,"monthly_limit":5000}
    })
    .to_string();
    let profile = json!({
        "account":{"email":"work@example.test"},
        "organization":{
            "uuid":"00000000-0000-0000-0000-000000000001",
            "organization_type":"claude_pro","rate_limit_tier":"default_claude_ai"
        }
    })
    .to_string();
    let query = |args: &[&str], profile_status, offline, profiles: usize| {
        let (origin, server) = super::oauth_usage::serve_http_routes(
            vec![
                ("GET /api/oauth/profile", profile_status, profile.clone()),
                ("GET /api/oauth/usage", 200, usage.clone()),
            ],
            profiles * 2,
        );
        let output = hermetic(&env, &mut env.rimz())
            .arg("accounts")
            .args(args)
            .env("RIMZ_OAUTH_USAGE_OFFLINE", if offline { "1" } else { "0" })
            .env(
                "RIMZ_CLAUDE_OAUTH_USAGE_URL",
                format!("{origin}/api/oauth/usage"),
            )
            .output()
            .unwrap();
        let text = succeeded(&output);
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.join().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.starts_with("GET /api/oauth/profile"))
                .count(),
            profiles
        );
        assert_eq!(requests.len(), profiles * 2);
        text
    };
    let rows: Value = serde_json::from_str(&query(&["list", "--json"], 200, false, 2)).unwrap();
    for (name, plan, label) in [
        ("work", "pro", "Claude Pro"),
        ("other", "max_5x", "Claude Max 5x"),
    ] {
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == format!("claude@{name}"))
            .unwrap();
        assert_eq!(row["plan"], plan);
        assert_eq!(row["plan_label"], label);
        assert_eq!(row["metered"], true);
        assert!(!row["windows"].as_array().unwrap().is_empty());
        assert!(!row["extra_credits"].is_null());
    }
    let text = query(&["list"], 200, false, 0);
    assert!(
        text.contains("Claude Pro") && text.contains("Claude Max 5x"),
        "{text}"
    );
    let show = query(&["show", "claude@work"], 200, false, 0);
    assert!(
        show.contains("Claude Pro") && !show.contains("Claude Max"),
        "{show}"
    );
    let refreshed: Value =
        serde_json::from_str(&query(&["list", "--refresh", "--json"], 200, false, 2)).unwrap();
    let offline: Value =
        serde_json::from_str(&query(&["list", "--refresh", "--json"], 200, true, 0)).unwrap();
    let failed: Value =
        serde_json::from_str(&query(&["list", "--refresh", "--json"], 500, false, 2)).unwrap();
    for result in [&refreshed, &offline, &failed] {
        for original in rows.as_array().unwrap() {
            let row = result
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["account"] == original["account"])
                .unwrap();
            for field in [
                "plan",
                "plan_label",
                "windows",
                "extra_credits",
                "reset_credits",
                "metered",
                "status",
            ] {
                let normalized = |value: &Value| {
                    let mut value = value.clone();
                    if field == "windows" {
                        for window in value.as_array_mut().unwrap() {
                            if let Some(observed) = window.get_mut("observed_at") {
                                *observed = json!("<observation>");
                            }
                        }
                    }
                    value
                };
                assert_eq!(
                    normalized(&row[field]),
                    normalized(&original[field]),
                    "{field}"
                );
            }
        }
    }
    let cache = std::fs::read_to_string(env.runtime_paths().shared_accounts_path()).unwrap();
    assert!(
        !cache.contains("example.test")
            && !cache.contains("00000000-0000-0000-0000-000000000001")
            && !cache.contains("synthetic-")
    );
}

#[cfg(unix)]
#[test]
fn live_profile_names_label_reports_without_changing_plan_ids() {
    let env = Env::new();
    let (answer, _) = write_fake_claude(&env);
    std::fs::write(answer, "echo '{\"loggedIn\":false}'\n").unwrap();
    for name in ["work", "other"] {
        let home = env.home_root.join(name);
        succeeded(&accounts(
            &env,
            &["add", "claude", name, "--home", home.to_str().unwrap()],
        ));
        std::fs::write(
            home.join(".credentials.json"),
            json!({"claudeAiOauth": {
                "accessToken": format!("synthetic-{name}"),
                "expiresAt": 4102444800000_u64,
                "scopes": ["user:profile"],
                "subscriptionType": "max", "rateLimitTier": "default_claude_max_5x"
            }})
            .to_string(),
        )
        .unwrap();
        let auth = json!({
            "loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max",
            "email":format!("{name}@example.test"),"orgId":"org"
        });
        std::fs::write(
            home.join("claude-auth"),
            format!("printf '%s\\n' '{auth}'\n"),
        )
        .unwrap();
    }
    let query = |args: &[&str], branding: (&str, &str), profile_status, offline, profiles| {
        let profile = json!({
            "account":{"email":"work@example.test"},
            "organization":{
                "uuid":"org", "organization_type":"claude_max",
                "rate_limit_tier":branding.0, "plan_display_name":branding.1,
                "plan_display_label":"Not the name plan"
            }
        });
        let (origin, server) = super::oauth_usage::serve_http_routes(
            vec![
                (
                    "GET /api/oauth/profile",
                    profile_status,
                    profile.to_string(),
                ),
                ("GET /api/oauth/usage", 200, "{}".into()),
            ],
            profiles * 2,
        );
        let output = hermetic(&env, &mut env.rimz())
            .arg("accounts")
            .args(args)
            .env("RIMZ_OAUTH_USAGE_OFFLINE", if offline { "1" } else { "0" })
            .env(
                "RIMZ_CLAUDE_OAUTH_USAGE_URL",
                format!("{origin}/api/oauth/usage"),
            )
            .output()
            .unwrap();
        let requests = server.join().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.starts_with("GET /api/oauth/profile"))
                .count(),
            profiles,
            "{requests:?}"
        );
        assert_eq!(requests.len(), profiles * 2, "{requests:?}");
        succeeded(&output)
    };
    let assert_plans = |text: &str, plan: &str, label: &str| {
        let rows: Value = serde_json::from_str(text).unwrap();
        for (name, plan, label) in [("work", plan, label), ("other", "max_5x", "Claude Max 5x")] {
            let row = rows
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["account"] == format!("claude@{name}"))
                .unwrap();
            assert_eq!(row["plan"], plan, "{row}");
            assert_eq!(row["plan_label"], label, "{row}");
            assert!(
                row.get("plan_name").is_none(),
                "the JSON surface is unchanged: {row}"
            );
        }
    };
    let ultra = ("default_claude_max_20x", "Ultra");
    assert_plans(
        &query(&["list", "--json"], ultra, 200, false, 2),
        "max_20x",
        "Claude Ultra",
    );
    for args in [vec!["list"], vec!["show", "claude@work"]] {
        let text = query(&args, ultra, 200, false, 0);
        assert!(text.contains("Claude Ultra"), "{text}");
    }
    for (status, offline, profiles) in [(200, false, 2), (200, true, 0), (500, false, 2)] {
        assert_plans(
            &query(
                &["list", "--refresh", "--json"],
                ultra,
                status,
                offline,
                profiles,
            ),
            "max_20x",
            "Claude Ultra",
        );
    }
    assert_plans(
        &query(
            &["list", "--refresh", "--json"],
            ("default_claude_max_5x", "Max"),
            200,
            false,
            2,
        ),
        "max_5x",
        "Claude Max",
    );
}

#[cfg(unix)]
#[test]
fn list_probes_default_under_the_native_home_from_a_named_account_pane() {
    let env = Env::new();
    let home = env.home_root.join("work home");
    succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--home", home.to_str().unwrap()],
    ));
    let native_home = env.home_root.join(".claude");
    std::fs::create_dir_all(&native_home).unwrap();
    for (home, tier) in [
        (&home, "default_claude_max_20x"),
        (&native_home, "default_claude_max_5x"),
    ] {
        std::fs::write(
            home.join(".credentials.json"),
            json!({"claudeAiOauth": {
                "subscriptionType": "max",
                "rateLimitTier": tier,
                "expiresAt": 0,
                "scopes": []
            }})
            .to_string(),
        )
        .unwrap();
    }
    let log = env.home_root.join("claude-probe-homes");
    crate::common::write_path_shim(
        &provider_bin(&env),
        "claude",
        &format!(
            "case \"$*\" in\n  \"auth status\") printf '%s\\n' \"${{CLAUDE_CONFIG_DIR:-unset}}\" >> '{}'; echo '{{\"loggedIn\": true, \"authMethod\": \"claude.ai\", \"subscriptionType\": \"max\"}}';;\n  *) echo 0.0.0;;\nesac",
            log.display()
        ),
    );
    let text = succeeded(
        &hermetic(&env, &mut env.rimz())
            .env("CLAUDE_CONFIG_DIR", &home)
            .args(["accounts", "list"])
            .output()
            .unwrap(),
    );
    assert!(text.contains("Claude Max 20x"), "{text}");
    assert!(text.contains("Claude Max 5x"), "{text}");
    let rows: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
    for (name, plan, label) in [
        ("claude@work", "max_20x", "Claude Max 20x"),
        ("claude@default", "max_5x", "Claude Max 5x"),
    ] {
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == name)
            .unwrap();
        assert_eq!(row["plan"], plan, "{row}");
        assert_eq!(row["plan_label"], label, "{row}");
        assert_eq!(row["status"], "ready", "{row}");
        assert_eq!(row["metered"], true, "{row}");
    }
    let probes = std::fs::read_to_string(log).unwrap();
    let mut homes: Vec<_> = probes.lines().collect();
    homes.sort_unstable();
    assert_eq!(homes, [home.to_str().unwrap(), "unset"]);
}

#[cfg(unix)]
#[test]
fn list_probes_a_logged_out_account_again_on_every_run() {
    const LOGGED_OUT: &str = "/bin/echo '{\"loggedIn\": false, \"authMethod\": \"none\"}'; exit 1";
    const LOGGED_IN: &str = "/bin/echo '{\"loggedIn\": true, \"authMethod\": \"claude.ai\", \"subscriptionType\": \"max\"}'";
    let env = Env::new();
    let home = env.home_root.join("work home");
    succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--home", home.to_str().unwrap()],
    ));
    let (answer, log) = write_fake_claude(&env);
    let work = || -> Value {
        let rows: Value =
            serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == "claude" && row["account"] == "claude@work")
            .cloned()
            .expect("work row")
    };
    let probes = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count()
    };

    std::fs::write(&answer, LOGGED_OUT).unwrap();
    let row = work();
    assert_eq!(row["status"], "logged_out", "{row}");
    assert_eq!(
        row["problem"],
        format!(
            "claude account `work` is logged out; log in once: CLAUDE_CONFIG_DIR='{}' claude",
            home.display()
        )
    );
    let text = succeeded(&accounts(&env, &["list"]));
    assert!(text.contains("  logged out  "), "{text}");
    assert!(text.lines().all(|line| line.trim_end() == line), "{text:?}");
    // Both accounts answered logged out within the TTL, and both are asked again.
    let cold = probes();
    assert_eq!(work()["status"], "logged_out");
    assert_eq!(probes(), cold + 2, "each cached logout is probed once more");

    let cached = probes();
    succeeded(&accounts(&env, &["show", "claude", "--json", "--refresh"]));
    assert_eq!(
        probes(),
        cached + 2,
        "explicit refresh probes each login once"
    );

    std::fs::write(&answer, LOGGED_IN).unwrap();
    let row = work();
    assert_eq!(row["status"], "ready", "a login made since shows at once");
    assert_eq!(row.get("problem"), None, "{row}");
    assert_eq!(row["metered"], true, "{row}");
    let settled = probes();
    assert_eq!(work()["status"], "ready");
    assert_eq!(probes(), settled, "a logged-in record keeps the due rule");
}

#[cfg(unix)]
#[test]
fn list_reads_the_recorded_login_and_probes_an_ambiguous_record_again() {
    let env = Env::new();
    for name in ["out", "bare", "legacy", "kept"] {
        succeeded(&accounts(&env, &["add", "claude", name]));
    }
    // Only `out` is logged out; a fresh probe of the others finds a login.
    let log = env.home_root.join("claude-probes");
    crate::common::write_path_shim(
        &provider_bin(&env),
        "claude",
        &format!(
            "case \"$*\" in\n  \"auth status\") echo \"$CLAUDE_CONFIG_DIR\" >> '{log}'\n    case \"$CLAUDE_CONFIG_DIR\" in\n      */out) /bin/echo '{{\"loggedIn\": false}}'; exit 1;;\n      *) /bin/echo '{{\"loggedIn\": true, \"authMethod\": \"claude.ai\"}}';;\n    esac;;\n  *) echo 0.0.0;;\nesac",
            log = log.display()
        ),
    );
    // What a room's sidebar publishes while a Claude agent runs: every
    // account keeps the CLI version, logged out or not.
    let now_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let record = |login: Option<&str>| {
        let mut record = json!({
            "probed_at_ms": now_ms - 1_000,
            "ok": true,
            "account": {"version": "2.1.0"},
        });
        if let Some(login) = login {
            record["login"] = json!(login);
        }
        record
    };
    let cache = env.rimz_home().join("cache/providers/accounts.json");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(
        &cache,
        json!({"logins": {
            "claude@default": record(Some("logged_in")),
            "claude@out": record(Some("logged_out")),
            "claude@bare": record(Some("logged_in")),
            "claude@legacy": record(None),
            // A check that failed after a logout: the answer is kept, and the
            // failure backs off rather than counting as stale.
            "claude@kept": {
                "probed_at_ms": now_ms - 1_000,
                "consecutive_failures": 1,
                "ok": false,
                "account": {"version": "2.1.0"},
                "login": "logged_out",
                "login_at_ms": now_ms - 61_000,
                "probe_error": "spawn_failed",
            },
        }})
        .to_string(),
    )
    .unwrap();

    let rows: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
    let status = |name: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == "claude" && row["account"] == format!("claude@{name}"))
            .unwrap_or_else(|| panic!("no claude {name} row: {rows}"))["status"]
            .clone()
    };
    assert_eq!(status("out"), "logged_out", "{rows}");
    assert_eq!(status("bare"), "ready", "{rows}");
    assert_eq!(status("legacy"), "ready", "{rows}");
    assert_eq!(status("kept"), "logged_out", "{rows}");
    let kept = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["account"] == "claude@kept")
        .unwrap();
    assert_eq!(kept["login"], "logged_out", "{kept}");
    assert!(kept["login_at"].is_string(), "{kept}");
    assert_eq!(kept["probe_error"], "could not start", "{kept}");
    let probed = std::fs::read_to_string(&log).unwrap_or_default();
    let mut probed: Vec<&str> = probed
        .lines()
        .map(|home| home.rsplit('/').next().unwrap())
        .collect();
    probed.sort_unstable();
    assert_eq!(
        probed,
        ["legacy", "out"],
        "the recorded logins keep the due rule"
    );
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&cache).unwrap()).unwrap();
    assert_eq!(stored["logins"]["claude@legacy"]["login"], "logged_in");
    assert_eq!(stored["logins"]["claude@out"]["login"], "logged_out");
    assert_eq!(stored["logins"]["claude@kept"]["login"], "logged_out");

    let table = succeeded(&accounts(&env, &["list"]));
    let line = table
        .lines()
        .find(|line| line.contains("kept"))
        .unwrap_or_else(|| panic!("no kept row: {table}"));
    assert!(line.contains("logged out · check failed"), "{table}");
    assert!(!table.contains("probe failed"), "{table}");
}

fn foreign_filesystem_dir() -> Option<tempfile::TempDir> {
    use std::os::unix::fs::MetadataExt;

    let device = |path: &std::path::Path| std::fs::metadata(path).map(|meta| meta.dev()).ok();
    let probe = Env::new();
    let home_device = device(&probe.home_root);
    let dir = ["/dev/shm", "/tmp", "/var/tmp"]
        .into_iter()
        .map(std::path::Path::new)
        .filter(|root| device(root).is_some_and(|dev| Some(dev) != home_device))
        .find_map(|root| tempfile::tempdir_in(root).ok());
    if dir.is_none() {
        crate::common::skip("no writable filesystem apart from the fixture HOME");
    }
    dir
}

#[test]
fn a_skills_directory_on_another_filesystem_keeps_its_rimz_links() {
    let Some(foreign) = foreign_filesystem_dir() else {
        return;
    };
    let env = Env::new();
    let home = foreign.path().join("work");
    let skills = home.join("skills");
    std::fs::create_dir_all(skills.join("user")).unwrap();
    let owned = env.agents_home().join("skills/owned");
    std::os::unix::fs::symlink(&owned, skills.join("owned")).unwrap();
    let added = succeeded(&accounts(
        &env,
        &["add", "claude", "work", "--home", home.to_str().unwrap()],
    ));
    assert!(
        added.contains(&format!("{} stays in the account home", skills.display())),
        "{added}"
    );
    assert!(skills.join("user").is_dir());
    assert_eq!(std::fs::read_link(skills.join("owned")).unwrap(), owned);
}

#[test]
fn a_history_entry_on_another_filesystem_stays_in_the_account_home_and_out_of_the_pool() {
    let Some(foreign) = foreign_filesystem_dir() else {
        return;
    };

    // One fixture per layout: the account home beside the default home, then
    // on another filesystem. Returns the default pool's spend and `add`'s stdout.
    let run = |env: &Env, home: &std::path::Path| -> (Value, String) {
        let session = home.join("projects/repo/session.jsonl");
        std::fs::create_dir_all(session.parent().unwrap()).unwrap();
        let now = rimz::agents::spending::unix_secs_now();
        let tod = now % 86_400;
        std::fs::write(
            &session,
            format!(
                r#"{{"timestamp":"{}T{:02}:{:02}:{:02}.000Z","costUSD":0.25,"requestId":"req-1","message":{{"id":"msg-1","usage":{{"input_tokens":1200,"output_tokens":80}}}}}}"#,
                rimz::agents::spending::utc_date(now),
                tod / 3_600,
                (tod % 3_600) / 60,
                tod % 60
            ) + "\n",
        )
        .unwrap();
        std::fs::create_dir_all(env.home_root.join(".claude")).unwrap();
        let added = succeeded(&accounts(
            env,
            &["add", "claude", "work", "--home", home.to_str().unwrap()],
        ));
        succeeded(&env.rimz().arg("stats").output().unwrap());
        let budget = env
            .rimz()
            .args(["budget", "--account", "claude", "--json"])
            .output()
            .unwrap();
        (serde_json::from_str(&succeeded(&budget)).unwrap(), added)
    };

    let local = Env::new();
    local.record(&local.project_root);
    let (spend, added) = run(&local, &local.home_root.join("work"));
    assert_eq!(spend["accounts"][0]["spend_usd"], 0.25, "{spend}\n{added}");

    let env = Env::new();
    env.record(&env.project_root);
    let native = env.home_root.join(".claude");
    let home = foreign.path().join("work");
    let (spend, added) = run(&env, &home);
    assert!(
        added.contains(&format!(
            "{} stays in the account home; it cannot move to {} on another filesystem",
            home.join("projects").display(),
            native.display()
        )),
        "{added}"
    );
    let entry = std::fs::symlink_metadata(home.join("projects")).unwrap();
    assert!(entry.is_dir(), "{added}");
    assert!(std::fs::symlink_metadata(native.join("projects")).is_err());
    assert_eq!(spend["accounts"][0]["spend_usd"], 0.0, "{spend}\n{added}");
}

/// Answer `thread/loaded/list` on the control socket under a Codex `home` with
/// the ids currently in the returned list, as the account's daemon would.
fn serve_loaded_threads(home: &std::path::Path) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    use tungstenite::Message;

    let control = home.join("app-server-control");
    std::fs::create_dir_all(&control).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(control.join("app-server-control.sock"))
        .expect("bind the stand-in control socket");
    let loaded = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let served = loaded.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut peer) = tungstenite::accept(stream.unwrap()) else {
                continue;
            };
            while let Ok(Message::Text(frame)) = peer.read() {
                let request: Value = serde_json::from_str(&frame).unwrap();
                let result = match request["method"].as_str() {
                    Some("initialize") => json!({"userAgent": "codex/0.154.0"}),
                    Some("thread/loaded/list") => json!({"data": *served.lock().unwrap()}),
                    _ => continue,
                };
                let response = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
                if peer
                    .send(Message::Text(response.to_string().into()))
                    .is_err()
                {
                    break;
                }
            }
        }
    });
    loaded
}

#[test]
fn accounts_add_refuses_a_history_switch_only_while_the_codex_daemon_has_sessions() {
    let env = Env::new();
    // A short name: the control socket under this home must fit a socket path.
    let home = env.home_root.join("cw");
    let home_arg = home.display().to_string();
    succeeded(&accounts(
        &env,
        &["add", "codex", "work", "--home", &home_arg],
    ));
    let sessions = home.join("sessions");
    let linked = std::fs::read_link(&sessions).expect("a shared account links its sessions");

    // The record Codex keeps for its app-server, naming a process this test owns.
    let mut daemon = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("spawn the stand-in daemon");
    let pid = daemon.id().to_string();
    let started = std::process::Command::new("ps")
        .args(["-p", &pid, "-o", "lstart="])
        .output()
        .expect("ps");
    let state_dir = home.join("app-server-daemon");
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut record = json!({
        "pid": daemon.id(),
        "processStartTime": String::from_utf8_lossy(&started.stdout).trim(),
    });
    if cfg!(target_os = "linux") {
        record["processIdentity"] = json!({
            "bootId": rimz::proc::boot_id().expect("Linux boot identity"),
            "startTicks": rimz::proc::process_start_token(daemon.id())
                .expect("Linux process start token")
                .rsplit(':')
                .next()
                .expect("Linux start ticks suffix")
                .parse::<u64>()
                .expect("numeric Linux start ticks"),
        });
    }
    std::fs::write(state_dir.join("app-server.pid"), record.to_string()).unwrap();

    // Linux confirms the native identity without `ps`. Keep the host `PATH`
    // for other platforms' text fallback; `add` probes no provider.
    let switch = |name: &str| {
        env.rimz()
            .env("RIMZ_TEST_CODEX_LOADED_THREADS_MS", "30000")
            .args([
                "accounts",
                "add",
                "codex",
                "work",
                "--history",
                "standalone",
            ])
            .output()
            .unwrap_or_else(|error| panic!("{name}: run rimz accounts add: {error}"))
    };
    let toggle = "`rimz config set remote_control.codex false`, rerun, then set it back to `true`";
    let config = "or remove `history = \"standalone\"` from `[accounts.codex.work]`";

    // A daemon that cannot be asked may hold a session.
    let silent = switch("silent");
    let after_silent = std::fs::read_link(&sessions);
    let loaded = serve_loaded_threads(&home);
    loaded.lock().unwrap().push("thread-a".to_owned());
    let holding = switch("holding");
    let after_holding = std::fs::read_link(&sessions);
    loaded.lock().unwrap().clear();
    let idle = switch("idle");
    let still_running = daemon.try_wait().expect("idle: poll the stand-in daemon");
    daemon.kill().expect("kill the stand-in daemon");
    daemon.wait().expect("reap the stand-in daemon");

    assert!(!silent.status.success(), "silent: unexpected success");
    let error = String::from_utf8_lossy(&silent.stderr);
    assert!(error.contains("cannot unlink `"), "silent: {error}");
    assert!(
        error.contains(&format!(
            "the remote-control daemon on the account did not report its sessions, so it may write through that link, which would be removed under it; stop it with {toggle}, {config}"
        )),
        "silent: {error}"
    );
    assert_eq!(
        after_silent.expect("silent: sessions link"),
        linked,
        "silent"
    );

    assert!(!holding.status.success(), "holding: unexpected success");
    let error = String::from_utf8_lossy(&holding.stderr);
    assert!(error.contains("cannot unlink `"), "holding: {error}");
    assert!(
        error.contains(&format!(
            "the remote-control daemon on the account holds 1 live session(s) that write through that link, which would be removed under them; close them in the remote client and rerun once the daemon has unloaded them, or stop the daemon with {toggle}, {config}"
        )),
        "holding: {error}"
    );
    assert_eq!(
        after_holding.expect("holding: sessions link"),
        linked,
        "holding"
    );

    // Idle, the daemon does not block the switch and is left running.
    assert!(
        idle.status.success(),
        "idle: stderr: {}",
        String::from_utf8_lossy(&idle.stderr)
    );
    assert!(still_running.is_none(), "idle: {still_running:?}");
    assert!(std::fs::symlink_metadata(&sessions).is_err(), "idle");
}

#[test]
fn list_prints_the_plan_its_own_usage_refresh_just_read() {
    use rimz::agents::AgentAccount;
    use rimz::agents::account::{AccountStamps, AccountsCache, ProviderRecord};
    let env = Env::new();
    let codex_home = env.home_root.join(".codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(
        codex_home.join("auth.json"),
        r#"{"OPENAI_API_KEY":null,"tokens":{"access_token":"codex-token","account_id":"acc_123"}}"#,
    )
    .unwrap();
    let (origin, server) = super::oauth_usage::serve_http_routes(
        vec![(
            "GET /backend-api/wham/usage",
            200,
            json!({
                "plan_type": "pro",
                "rate_limit": {"primary_window": {
                    "used_percent": 42, "reset_at": 4102444800_u64, "limit_window_seconds": 18000
                }}
            })
            .to_string(),
        )],
        2,
    );
    std::fs::write(
        codex_home.join("config.toml"),
        format!("chatgpt_base_url = \"{origin}/backend-api\"\n"),
    )
    .unwrap();
    // A fresh record read as Plus well before this run, so no probe is due.
    let now = rimz::utils::time::unix_now_ms();
    env.publish_accounts(&AccountsCache {
        logins: std::collections::BTreeMap::from([(
            rimz::ids::LoginKey::default_for(rimz::ids::AgentKind::new_unchecked("codex")),
            ProviderRecord {
                probed_at_ms: now,
                ok: true,
                account: Some(AgentAccount {
                    plan: Some("plus".to_owned()),
                    metered: Some(true),
                    ..Default::default()
                }),
                stamps: AccountStamps {
                    plan_at_ms: Some(now - 60_000),
                    ..Default::default()
                },
                ..Default::default()
            },
        )]),
    });
    let output = hermetic(&env, &mut env.rimz())
        .args(["accounts", "list", "--refresh", "--json"])
        .env("RIMZ_OAUTH_USAGE_OFFLINE", "0")
        .env("RIMZ_CODEX_BIN", env.home_root.join("missing-codex"))
        .env("RIMZ_CODEX_APP_SERVER_SOCK", "")
        .output()
        .unwrap();
    let rows: Value = serde_json::from_str(&succeeded(&output)).unwrap();
    let requests = server.join().unwrap();
    assert!(!requests.is_empty(), "the refresh read usage");
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["account"] == "codex@default")
        .unwrap_or_else(|| panic!("no codex row: {rows}"));
    assert_eq!(row["plan"], "pro", "{row}");
}

#[test]
fn accounts_add_antigravity_defaults_to_shared_and_keeps_standalone_separate() {
    let bwrap = match rimz::sandbox::preflight(rimz::config::Isolation::Scoped) {
        Ok(Some(path)) => path,
        Ok(None) => unreachable!("scoped preflight returns bwrap"),
        Err(err) => {
            crate::common::skip(&format!("bubblewrap unusable: {err}"));
            return;
        }
    };
    let env = Env::new();
    let bwrap_bin = env.home_root.join("bwrap-bin");
    std::fs::create_dir_all(&bwrap_bin).unwrap();
    std::os::unix::fs::symlink(&bwrap, bwrap_bin.join("bwrap")).unwrap();
    let run_accounts = |env: &Env, args: &[&str]| {
        hermetic(env, &mut env.rimz())
            .env("PATH", &bwrap_bin)
            .arg("accounts")
            .args(args)
            .output()
            .expect("run rimz accounts")
    };
    let default_dir = env.home_root.join(".gemini/antigravity-cli");
    let work_dir = env.rimz_home().join("accounts/antigravity/work");
    let solo_dir = env.rimz_home().join("accounts/antigravity/solo");

    // New account without --history defaults to shared; hooks land in default dir only.
    let added = succeeded(&run_accounts(&env, &["add", "antigravity", "work"]));
    assert!(
        added.contains("shares sessions, history, and settings with"),
        "{added}"
    );
    let config = std::fs::read_to_string(env.rimz_home().join("config.toml")).unwrap();
    let parsed: rimz::config::MachineConfig = toml::from_str(&config).unwrap();
    assert_eq!(
        parsed.accounts.antigravity["work"].history,
        rimz::config::AccountHistory::Shared,
        "{config}"
    );
    assert!(default_dir.join("settings.json").is_file());
    let work_entries: Vec<_> = std::fs::read_dir(&work_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(work_entries, vec!["antigravity-oauth-token"]);
    assert_eq!(
        std::fs::metadata(work_dir.join("antigravity-oauth-token"))
            .unwrap()
            .len(),
        0
    );

    // `accounts show --json` reports the shared account's own directory.
    let shown: Value = serde_json::from_str(&succeeded(&run_accounts(
        &env,
        &["show", "antigravity@work", "--json"],
    )))
    .unwrap();
    let row = &shown.as_array().unwrap()[0];
    assert_eq!(
        row["home"].as_str(),
        Some(work_dir.to_str().unwrap()),
        "{row}"
    );
    assert_eq!(row["history"].as_str(), Some("shared"), "{row}");
    assert_eq!(row["pool"].as_str(), Some("antigravity@default"), "{row}");

    // --history standalone keeps its own settings and never claims shared settings.
    let solo_added = succeeded(&run_accounts(
        &env,
        &["add", "antigravity", "solo", "--history", "standalone"],
    ));
    assert!(
        solo_added.contains("keeps its own login, settings, sessions, and history"),
        "{solo_added}"
    );
    assert!(!solo_added.contains("shares settings"), "{solo_added}");
    assert!(solo_dir.join("settings.json").is_file());

    // Redeclaring standalone without --history keeps it standalone.
    let solo_rerun = succeeded(&run_accounts(&env, &["add", "antigravity", "solo"]));
    assert!(
        solo_rerun.contains("keeps its own login, settings, sessions, and history"),
        "{solo_rerun}"
    );

    // Switching standalone to shared sets aside its history/settings without links
    // and leaves the default directory untouched.
    std::fs::create_dir_all(solo_dir.join("conversations")).unwrap();
    std::fs::write(solo_dir.join("conversations/c1.db"), "conv").unwrap();
    std::fs::write(solo_dir.join("antigravity-oauth-token"), "{\"id\":1}").unwrap();
    std::fs::write(solo_dir.join("installation_id"), "solo-id").unwrap();
    let default_settings_before = std::fs::read(default_dir.join("settings.json")).unwrap();

    let switched = succeeded(&run_accounts(
        &env,
        &["add", "antigravity", "solo", "--history", "shared"],
    ));
    assert!(
        switched.contains("shares sessions, history, and settings with"),
        "{switched}"
    );
    let mut solo_entries: Vec<_> = std::fs::read_dir(&solo_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    solo_entries.sort();
    assert_eq!(
        solo_entries,
        vec![".rimz-aside", "antigravity-oauth-token", "installation_id"]
    );
    assert_eq!(
        std::fs::read_to_string(aside(&solo_dir).join("conversations/c1.db")).unwrap(),
        "conv"
    );
    assert_eq!(
        std::fs::read(default_dir.join("settings.json")).unwrap(),
        default_settings_before
    );
    assert!(!default_dir.join("conversations").exists());

    // `rimz config set accounts.antigravity.<n>.history` switches mode in config.toml.
    succeeded(
        &hermetic(&env, &mut env.rimz())
            .env("PATH", &bwrap_bin)
            .args([
                "config",
                "set",
                "accounts.antigravity.solo.history",
                "standalone",
            ])
            .output()
            .unwrap(),
    );
    succeeded(
        &hermetic(&env, &mut env.rimz())
            .env("PATH", &bwrap_bin)
            .args([
                "config",
                "set",
                "accounts.antigravity.solo.history",
                "shared",
            ])
            .output()
            .unwrap(),
    );
    let after_set: Value = serde_json::from_str(&succeeded(&run_accounts(
        &env,
        &["show", "antigravity@solo", "--json"],
    )))
    .unwrap();
    assert_eq!(
        after_set[0]["history"].as_str(),
        Some("shared"),
        "{after_set}"
    );
    assert_eq!(
        after_set[0]["pool"].as_str(),
        Some("antigravity@default"),
        "{after_set}"
    );

    // `rimz agents explain` on a shared account plans file binds without creating default dir.
    let explain_env = Env::new();
    let explain_default = explain_env.home_root.join(".gemini/antigravity-cli");
    let explain_work = explain_env.rimz_home().join("accounts/antigravity/work");
    std::fs::create_dir_all(&explain_work).unwrap();
    std::fs::write(explain_work.join("antigravity-oauth-token"), "").unwrap();
    std::fs::write(
        explain_env.rimz_home().join("config.toml"),
        format!(
            "[accounts.antigravity.work]\nhome = '{}'\n[accounts.use]\nantigravity = 'work'\n",
            explain_work.display()
        ),
    )
    .unwrap();
    let explained = succeeded(
        &hermetic(&explain_env, &mut explain_env.rimz())
            .env("PATH", &bwrap_bin)
            .args(["agents", "explain", "antigravity", "--json"])
            .output()
            .unwrap(),
    );
    assert!(
        !explain_default.exists(),
        "explain must not create default dir"
    );
    let explained: Value = serde_json::from_str(&explained).unwrap();
    assert_eq!(
        explained["env"]["RIMZ_ANTIGRAVITY_LOGIN_HOME"].as_str(),
        Some(explain_work.to_str().unwrap()),
        "{explained}"
    );
    assert!(
        explained["env"].get("RIMZ_ANTIGRAVITY_HOME").is_none(),
        "{explained}"
    );
    let argv: Vec<&str> = explained["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        argv.windows(3).any(|w| {
            w[0] == "--bind"
                && w[1]
                    == explain_work
                        .join("antigravity-oauth-token")
                        .to_str()
                        .unwrap()
                && w[2]
                    == explain_default
                        .join("antigravity-oauth-token")
                        .to_str()
                        .unwrap()
        }),
        "{argv:?}"
    );
    assert!(
        !argv.windows(3).any(|w| {
            w[0] == "--bind"
                && w[1] == explain_work.to_str().unwrap()
                && w[2] == explain_default.to_str().unwrap()
        }),
        "{argv:?}"
    );
}

#[test]
fn accounts_json_applies_capacity_overrides_and_warns_on_invalid_entries() {
    let env = Env::new();
    let cache = env.runtime_paths().shared_accounts_path();
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let now_ms = rimz::utils::time::unix_now_ms();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        r#"
[accounts.capacity.antigravity]
ultra = { units = 500 }

[accounts.capacity.nope]
pro = { units = 100 }

[accounts.capacity.copilot]
pro = { units = 100 }

[accounts.capacity.claude]
bogus = { units = 100 }
pro = 160
max = { until = "2026-12-31" }
ultra = { units = 160, extra = true }

[accounts.capacity.codex]
team_standard = { units = 0 }
team_premium = { units = -5 }
plus = { units = "160" }
pro_100 = { units = 160, until = "2026-02-30" }
pro_200 = { units = 160, until = 2026-12-31T00:00:00Z }
"#,
    )
    .unwrap();
    std::fs::write(
        &cache,
        serde_json::to_vec(&json!({
            "logins": {
                "antigravity@default": {
                    "probed_at_ms": now_ms,
                    "ok": true,
                    "login": "logged_in",
                    "login_at_ms": now_ms,
                    "account": {
                        "plan": "Google AI Ultra",
                        "metered": true
                    }
                },
                "codex@default": {
                    "probed_at_ms": now_ms,
                    "ok": true,
                    "login": "logged_in",
                    "login_at_ms": now_ms,
                    "account": {
                        "plan": "team",
                        "metered": true
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let output = hermetic(&env, &mut env.rimz())
        .args(["accounts", "--json"])
        .output()
        .expect("run rimz accounts --json");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in [
        "accounts.capacity.nope",
        "accounts.capacity.copilot",
        "accounts.capacity.claude.bogus",
        "accounts.capacity.claude.pro",
        "accounts.capacity.claude.max",
        "accounts.capacity.claude.ultra",
        "accounts.capacity.codex.team_standard.units",
        "accounts.capacity.codex.team_premium.units",
        "accounts.capacity.codex.plus.units",
        "accounts.capacity.codex.pro_100.until",
        "accounts.capacity.codex.pro_200.until",
    ] {
        assert!(
            stderr.contains(expected),
            "expected warning for `{expected}` on stderr: {stderr}"
        );
    }
    let rows: Value = serde_json::from_slice(&output.stdout).expect("accounts json");
    let find = |account: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == account)
            .unwrap()
    };
    let agy = find("antigravity@default");
    assert_eq!(agy["plan_key"], "ultra");
    assert_eq!(
        agy["capacity"],
        json!({
            "units": 500,
            "unit": "google_ai_pro_week_percent",
            "source": "override"
        })
    );
    let codex = find("codex@default");
    assert_eq!(codex["plan_key"], "team_standard");
    assert_eq!(
        codex["capacity"],
        json!({
            "units": 100,
            "unit": "chatgpt_plus_week_percent",
            "source": "builtin"
        })
    );

    // Non-table `[accounts] capacity = "bad"` also warns and keeps built-in sizing.
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[accounts]\ncapacity = \"bad\"\n",
    )
    .unwrap();
    let bad_root = hermetic(&env, &mut env.rimz())
        .args(["accounts", "--json"])
        .output()
        .expect("run rimz accounts --json with non-table capacity");
    assert!(
        bad_root.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&bad_root.stderr)
    );
    let bad_stderr = String::from_utf8_lossy(&bad_root.stderr);
    assert!(
        bad_stderr.contains("accounts.capacity"),
        "expected non-table capacity warning on stderr: {bad_stderr}"
    );
    let bad_rows: Value = serde_json::from_slice(&bad_root.stdout).expect("accounts json");
    let bad_agy = bad_rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["account"] == "antigravity@default")
        .unwrap();
    assert_eq!(
        bad_agy["capacity"],
        json!({
            "units": 2000,
            "unit": "google_ai_pro_week_percent",
            "source": "builtin"
        })
    );

    // Strict machine-config loaders (such as `rimz accounts use --global`)
    // succeed even when `config.toml` holds an invalid capacity override.
    let use_output = hermetic(&env, &mut env.rimz())
        .args(["accounts", "use", "--global", "codex", "default"])
        .output()
        .expect("run rimz accounts use --global");
    assert!(
        use_output.status.success(),
        "strict loader must not fail on invalid capacity override; stderr: {}",
        String::from_utf8_lossy(&use_output.stderr)
    );
}

#[test]
fn accounts_history_and_quota_week_read_the_shared_ledger() {
    use std::collections::BTreeMap;

    use jiff::{SignedDuration, Timestamp, tz::TimeZone};
    use rimz::agents::account::{AccountUsageKey, RateLimitCacheEntry, RateLimitsCache};
    use rimz::agents::context::WindowSource;
    use rimz::agents::spending::quota::{
        self, QuotaIdentity, QuotaRedeem, QuotaWindowReset, RedeemTrigger, SnapshotInput,
    };
    use rimz::agents::{AgentRateLimits, ProviderAccountScope, ProviderLogin, RateLimitWindow};
    use rimz::config::AccountCapacityOverrides;
    use rimz::disk::paths::SpendingHistoryPaths;
    use rimz::ids::{AgentKind, LoginKey, LoginName};

    let env = Env::new();
    let work_home = env.rimz_home().join("accounts/claude/work");
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::create_dir_all(env.home_root.join(".claude")).unwrap();
    std::fs::create_dir_all(env.home_root.join(".codex")).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!("[accounts.claude.work]\nhome = '{}'\n", work_home.display()),
    )
    .unwrap();

    let now = Timestamp::now()
        .round(jiff::Unit::Second)
        .expect("whole second");
    let now_ms = now.as_millisecond().max(0) as u64;
    let week_reset = now + SignedDuration::from_hours(5 * 24);
    let week_start = week_reset - SignedDuration::from_hours(7 * 24);
    let snap1_at = now - SignedDuration::from_hours(36);
    let redeem_at = now - SignedDuration::from_hours(24);
    let snap2_at = redeem_at + SignedDuration::from_mins(1);
    let codex_at = now - SignedDuration::from_hours(3);
    let codex_ready_reset = codex_at + SignedDuration::from_hours(7 * 24);

    let history = SpendingHistoryPaths::under(&env.rimz_home().join("accounts"));
    let ambient = BTreeMap::from([("HOME".to_owned(), env.home_root.display().to_string())]);
    let claude_work_login = ProviderLogin::named(
        AgentKind::new_unchecked("claude"),
        "work".parse::<LoginName>().unwrap(),
        work_home.clone(),
    )
    .unwrap();
    let codex_default_login = ProviderLogin::default_for(AgentKind::new_unchecked("codex"));
    let work_id = quota::identity_for_login(
        &claude_work_login,
        &ProviderAccountScope::KindWide,
        &ambient,
        &history,
    )
    .expect("work identity");
    let codex_id = quota::identity_for_login(
        &codex_default_login,
        &ProviderAccountScope::KindWide,
        &ambient,
        &history,
    )
    .expect("codex identity");
    let foreign_id = QuotaIdentity {
        provider: AgentKind::new_unchecked("claude"),
        home: std::path::PathBuf::from("claude/foreign-home"),
        scope: None,
    };

    let win = |duration_mins: u32, used: u8, resets_at: Timestamp, observed_at: Timestamp| {
        RateLimitWindow {
            used_percentage: Some(used),
            resets_at: Some(resets_at),
            duration_mins: Some(duration_mins),
            observed_at: Some(observed_at),
            source: WindowSource::Authoritative,
            ..Default::default()
        }
    };
    let overrides = AccountCapacityOverrides::default();
    let utc = TimeZone::UTC;

    assert!(
        quota::record_snapshot(
            &history,
            SnapshotInput {
                identity: work_id.clone(),
                account_id: Some("acct-work".to_owned()),
                plan: Some("max_5x".to_owned()),
                windows: vec![win(10_080, 80, week_reset, snap1_at)],
                overrides: &overrides,
                time_zone: &utc,
            },
        )
        .unwrap()
    );
    quota::record_redeem(
        &history,
        QuotaRedeem {
            at: redeem_at,
            provider: work_id.provider.clone(),
            home: work_id.home.clone(),
            request_id: "req-week-refill".to_owned(),
            trigger: RedeemTrigger::Manual,
            reason: "manual".to_owned(),
            credits: 1,
            outcome: Some("reset".to_owned()),
            windows_reset: true,
            window_resets: vec![QuotaWindowReset {
                duration_mins: Some(10_080),
                resets_at: Some(week_reset),
            }],
            soonest_expiry: None,
            natural_reset: Some(week_reset),
            error: None,
            before: Some(vec![win(10_080, 80, week_reset, snap1_at)]),
            after: Some(vec![win(10_080, 10, week_reset, snap2_at)]),
        },
    )
    .unwrap();
    assert!(
        quota::record_snapshot(
            &history,
            SnapshotInput {
                identity: work_id.clone(),
                account_id: Some("acct-work".to_owned()),
                plan: Some("max_5x".to_owned()),
                windows: vec![win(10_080, 10, week_reset, snap2_at)],
                overrides: &overrides,
                time_zone: &utc,
            },
        )
        .unwrap()
    );
    assert!(
        quota::record_snapshot(
            &history,
            SnapshotInput {
                identity: codex_id.clone(),
                account_id: Some("acct-codex".to_owned()),
                plan: Some("plus".to_owned()),
                windows: vec![win(10_080, 0, codex_ready_reset, codex_at)],
                overrides: &overrides,
                time_zone: &utc,
            },
        )
        .unwrap()
    );
    assert!(
        quota::record_snapshot(
            &history,
            SnapshotInput {
                identity: foreign_id,
                account_id: Some("acct-foreign".to_owned()),
                plan: Some("pro".to_owned()),
                windows: vec![win(10_080, 42, week_reset, codex_at)],
                overrides: &overrides,
                time_zone: &utc,
            },
        )
        .unwrap()
    );

    // Inject an undecodable line into the newest segment to verify skipping.
    let seg_path = history.quota(codex_at.to_zoned_datetime(utc).date());
    let mut raw = std::fs::read(&seg_path).unwrap();
    raw.extend_from_slice(b"{not valid json\n");
    std::fs::write(&seg_path, raw).unwrap();

    // 1. Refusal without --json (exit 2, names --json).
    let no_json = accounts(&env, &["history"]);
    assert_eq!(no_json.status.code(), Some(2), "{no_json:?}");
    let no_json_err = String::from_utf8_lossy(&no_json.stderr);
    assert!(
        no_json_err.contains("JSON only") && no_json_err.contains("--json"),
        "{no_json_err}"
    );

    // 2. Full envelope: oldest-first records, foreign excluded, corrupt skipped, derived event
    //    present.
    let full: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["history", "--json"]))).unwrap();
    assert!(full["as_of"].is_string());
    assert!(full["since"].is_string());
    assert!(full["until"].is_string());
    let records = full["records"].as_array().unwrap();
    assert_eq!(records.len(), 4, "{full}");
    assert_eq!(records[0]["account"], "claude@work");
    assert_eq!(records[0]["kind"], "snapshot");
    assert_eq!(records[0]["at"], snap1_at.to_string());
    assert_eq!(records[1]["account"], "claude@work");
    assert_eq!(records[1]["kind"], "redeem");
    assert_eq!(records[1]["request_id"], "req-week-refill");
    assert_eq!(records[2]["account"], "claude@work");
    assert_eq!(records[2]["kind"], "snapshot");
    assert_eq!(records[2]["at"], snap2_at.to_string());
    assert_eq!(records[3]["account"], "codex@default");
    assert_eq!(records[3]["kind"], "snapshot");
    assert_eq!(records[3]["at"], codex_at.to_string());
    assert!(
        records
            .iter()
            .all(|record| record["home"] != "claude/foreign-home"),
        "foreign identity must be excluded: {full}"
    );
    let expected_event = json!({
        "kind": "refill",
        "at": snap2_at.to_string(),
        "after": snap1_at.to_string(),
        "account": "claude@work",
        "duration_mins": 10080,
        "cause": "redeem",
        "request_id": "req-week-refill",
        "percentage": 70
    });
    assert_eq!(full["events"], json!([expected_event]), "{full}");

    // 3. --kind filters records only, leaving derived events intact.
    let snaps_only: Value = serde_json::from_str(&succeeded(&accounts(
        &env,
        &["history", "--json", "--kind", "snapshot"],
    )))
    .unwrap();
    assert_eq!(snaps_only["records"].as_array().unwrap().len(), 3);
    assert!(
        snaps_only["records"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["kind"] == "snapshot")
    );
    assert_eq!(snaps_only["events"], json!([expected_event]));

    let redeems_only: Value = serde_json::from_str(&succeeded(&accounts(
        &env,
        &["history", "--json", "--kind", "redeem"],
    )))
    .unwrap();
    assert_eq!(redeems_only["records"].as_array().unwrap().len(), 1);
    assert_eq!(redeems_only["records"][0]["kind"], "redeem");
    assert_eq!(redeems_only["events"], json!([expected_event]));

    // 4. Account filter: KIND@NAME and KIND.
    let work_only: Value = serde_json::from_str(&succeeded(&accounts(
        &env,
        &["history", "--json", "claude@work"],
    )))
    .unwrap();
    assert_eq!(work_only["records"].as_array().unwrap().len(), 3);
    assert_eq!(work_only["events"], json!([expected_event]));

    let codex_only: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["history", "--json", "codex"]))).unwrap();
    assert_eq!(codex_only["records"].as_array().unwrap().len(), 1);
    assert_eq!(codex_only["records"][0]["account"], "codex@default");
    assert_eq!(codex_only["events"], json!([]));

    // 5. --since duration and explicit --since/--until timestamps, plus invalid range refusal.
    let recent: Value = serde_json::from_str(&succeeded(&accounts(
        &env,
        &["history", "--json", "--since", "12h"],
    )))
    .unwrap();
    assert_eq!(recent["records"].as_array().unwrap().len(), 1);
    assert_eq!(recent["records"][0]["account"], "codex@default");

    let bounded: Value = serde_json::from_str(&succeeded(&accounts(
        &env,
        &[
            "history",
            "--json",
            "--since",
            &snap1_at.to_string(),
            "--until",
            &snap2_at.to_string(),
        ],
    )))
    .unwrap();
    assert_eq!(bounded["records"].as_array().unwrap().len(), 3);
    assert_eq!(bounded["events"], json!([expected_event]));

    // `--since DUR` counts back from `--until`, not from `now`.
    let past_until = snap2_at + SignedDuration::from_mins(30);
    let expected_since = past_until - SignedDuration::from_hours(1);
    let dur_before_past: Value = serde_json::from_str(&succeeded(&accounts(
        &env,
        &[
            "history",
            "--json",
            "--since",
            "1h",
            "--until",
            &past_until.to_string(),
        ],
    )))
    .unwrap();
    assert_eq!(dur_before_past["since"], expected_since.to_string());
    assert_eq!(dur_before_past["until"], past_until.to_string());
    let past_records = dur_before_past["records"].as_array().unwrap();
    assert_eq!(past_records.len(), 2, "{dur_before_past}");
    assert_eq!(past_records[0]["kind"], "redeem");
    assert_eq!(past_records[1]["kind"], "snapshot");
    assert_eq!(past_records[1]["at"], snap2_at.to_string());

    let inverted = accounts(
        &env,
        &[
            "history",
            "--json",
            "--since",
            &snap2_at.to_string(),
            "--until",
            &snap1_at.to_string(),
        ],
    );
    assert_eq!(inverted.status.code(), Some(2), "{inverted:?}");

    // 6. `rimz accounts --json` populates `quota_week` on active 7d row and leaves it `null` on
    //    ready 7d row.
    let accounts_cache_path = env.runtime_paths().shared_accounts_path();
    std::fs::create_dir_all(accounts_cache_path.parent().unwrap()).unwrap();
    std::fs::write(
        &accounts_cache_path,
        serde_json::to_vec(&json!({
            "logins": {
                "claude@work": {
                    "probed_at_ms": now_ms,
                    "ok": true,
                    "login": "logged_in",
                    "login_at_ms": now_ms,
                    "account": { "plan": "max_5x", "metered": true, "account_id": "acct-work" }
                },
                "codex@default": {
                    "probed_at_ms": now_ms,
                    "ok": true,
                    "login": "logged_in",
                    "login_at_ms": now_ms,
                    "account": { "plan": "plus", "metered": true, "account_id": "acct-codex" }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut rl_cache = RateLimitsCache {
        refreshed_at_ms: now_ms,
        ..Default::default()
    };
    let work_key: LoginKey = "claude@work".parse().unwrap();
    let codex_key: LoginKey = "codex@default".parse().unwrap();
    rl_cache.entries.insert(
        AccountUsageKey::from(work_key),
        RateLimitCacheEntry {
            limits: AgentRateLimits {
                windows: vec![win(10_080, 10, week_reset, now)],
            },
            ..Default::default()
        },
    );
    rl_cache.entries.insert(
        AccountUsageKey::from(codex_key),
        RateLimitCacheEntry {
            limits: AgentRateLimits {
                windows: vec![win(10_080, 0, codex_ready_reset, codex_at)],
            },
            ..Default::default()
        },
    );
    env.publish_rate_limits(&rl_cache);

    let rows: Value = serde_json::from_str(&succeeded(&accounts(&env, &["--json"]))).unwrap();
    let find_row = |account: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == account)
            .unwrap_or_else(|| panic!("missing {account} in {rows}"))
    };
    let work_row = find_row("claude@work");
    assert_eq!(
        work_row["quota_week"],
        json!({
            "started_at": week_start.to_string(),
            "resets_at": week_reset.to_string(),
            "observed_from": snap1_at.to_string(),
            "refilled_percentage": 70,
            "events": [expected_event]
        }),
        "{work_row}"
    );
    let codex_row = find_row("codex@default");
    let codex_week = codex_row["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["duration_mins"] == 10080)
        .expect("codex weekly window");
    assert_eq!(codex_week["state"], "ready", "{codex_row}");
    assert_eq!(codex_row["quota_week"], Value::Null, "{codex_row}");
}

#[test]
fn accounts_history_and_quota_week_keep_default_and_declared_homes_apart_when_exported() {
    use std::collections::BTreeMap;

    use jiff::{SignedDuration, Timestamp, tz::TimeZone};
    use rimz::agents::account::{AccountUsageKey, RateLimitCacheEntry, RateLimitsCache};
    use rimz::agents::context::WindowSource;
    use rimz::agents::spending::quota::{self, SnapshotInput};
    use rimz::agents::{AgentRateLimits, ProviderAccountScope, ProviderLogin, RateLimitWindow};
    use rimz::config::AccountCapacityOverrides;
    use rimz::disk::paths::SpendingHistoryPaths;
    use rimz::ids::{AgentKind, LoginKey, LoginName};

    let env = Env::new();
    let native_home = env.home_root.join(".codex");
    let work_home = env.rimz_home().join("accounts/codex/work");
    std::fs::create_dir_all(&native_home).unwrap();
    std::fs::create_dir_all(&work_home).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!("[accounts.codex.work]\nhome = '{}'\n", work_home.display()),
    )
    .unwrap();

    let now = Timestamp::now()
        .round(jiff::Unit::Second)
        .expect("whole second");
    let now_ms = now.as_millisecond().max(0) as u64;
    let week_reset = now + SignedDuration::from_hours(5 * 24);
    let native_t1 = now - SignedDuration::from_hours(10);
    let native_t2 = now - SignedDuration::from_hours(8);
    let work_t1 = now - SignedDuration::from_hours(6);
    let work_t2 = now - SignedDuration::from_hours(4);

    let history = SpendingHistoryPaths::under(&env.rimz_home().join("accounts"));
    let clean_ambient = BTreeMap::from([("HOME".to_owned(), env.home_root.display().to_string())]);
    let default_login = ProviderLogin::default_for(AgentKind::new_unchecked("codex"));
    let work_login = ProviderLogin::named(
        AgentKind::new_unchecked("codex"),
        "work".parse::<LoginName>().unwrap(),
        work_home.clone(),
    )
    .unwrap();
    let default_id = quota::identity_for_login(
        &default_login,
        &ProviderAccountScope::KindWide,
        &clean_ambient,
        &history,
    )
    .unwrap();
    let work_id = quota::identity_for_login(
        &work_login,
        &ProviderAccountScope::KindWide,
        &clean_ambient,
        &history,
    )
    .unwrap();
    assert_ne!(default_id, work_id);

    let win = |used: u8, observed_at: Timestamp| RateLimitWindow {
        used_percentage: Some(used),
        resets_at: Some(week_reset),
        duration_mins: Some(10_080),
        observed_at: Some(observed_at),
        source: WindowSource::Authoritative,
        ..Default::default()
    };
    let overrides = AccountCapacityOverrides::default();
    let utc = TimeZone::UTC;
    // Default has a 20% refill; work has a 50% refill.
    for (id, account_id, used, at) in [
        (&default_id, "acct-native", 60, native_t1),
        (&default_id, "acct-native", 40, native_t2),
        (&work_id, "acct-work", 80, work_t1),
        (&work_id, "acct-work", 30, work_t2),
    ] {
        assert!(
            quota::record_snapshot(
                &history,
                SnapshotInput {
                    identity: id.clone(),
                    account_id: Some(account_id.to_owned()),
                    plan: Some("plus".to_owned()),
                    windows: vec![win(used, at)],
                    overrides: &overrides,
                    time_zone: &utc,
                },
            )
            .unwrap()
        );
    }

    let accounts_cache_path = env.runtime_paths().shared_accounts_path();
    std::fs::create_dir_all(accounts_cache_path.parent().unwrap()).unwrap();
    std::fs::write(
        &accounts_cache_path,
        serde_json::to_vec(&json!({
            "logins": {
                "codex@default": {
                    "probed_at_ms": now_ms,
                    "ok": true,
                    "login": "logged_in",
                    "login_at_ms": now_ms,
                    "account": { "plan": "plus", "metered": true, "account_id": "acct-native" }
                },
                "codex@work": {
                    "probed_at_ms": now_ms,
                    "ok": true,
                    "login": "logged_in",
                    "login_at_ms": now_ms,
                    "account": { "plan": "plus", "metered": true, "account_id": "acct-work" }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut rl_cache = RateLimitsCache {
        refreshed_at_ms: now_ms,
        ..Default::default()
    };
    let default_key: LoginKey = "codex@default".parse().unwrap();
    let work_key: LoginKey = "codex@work".parse().unwrap();
    rl_cache.entries.insert(
        AccountUsageKey::from(default_key),
        RateLimitCacheEntry {
            limits: AgentRateLimits {
                windows: vec![win(40, now)],
            },
            ..Default::default()
        },
    );
    rl_cache.entries.insert(
        AccountUsageKey::from(work_key),
        RateLimitCacheEntry {
            limits: AgentRateLimits {
                windows: vec![win(30, now)],
            },
            ..Default::default()
        },
    );
    env.publish_rate_limits(&rl_cache);

    let run_with_exported_work = |args: &[&str]| {
        let mut command = env.rimz();
        command.arg("accounts").args(args);
        hermetic(&env, &mut command);
        command.env("CODEX_HOME", &work_home);
        command
            .output()
            .expect("run rimz accounts with exported CODEX_HOME")
    };

    // With CODEX_HOME pointing to the declared `work` home, `history codex@default`
    // must still read only the native account's records, and `codex@work` only work's.
    let default_hist: Value = serde_json::from_str(&succeeded(&run_with_exported_work(&[
        "history",
        "--json",
        "codex@default",
    ])))
    .unwrap();
    let default_records = default_hist["records"].as_array().unwrap();
    assert_eq!(default_records.len(), 2, "{default_hist}");
    assert!(
        default_records
            .iter()
            .all(|r| r["account"] == "codex@default" && r["account_id"] == "acct-native"),
        "codex@default history must return only native records: {default_hist}"
    );
    assert_eq!(
        default_hist["events"][0]["percentage"], 20,
        "{default_hist}"
    );

    let work_hist: Value = serde_json::from_str(&succeeded(&run_with_exported_work(&[
        "history",
        "--json",
        "codex@work",
    ])))
    .unwrap();
    let work_records = work_hist["records"].as_array().unwrap();
    assert_eq!(work_records.len(), 2, "{work_hist}");
    assert!(
        work_records
            .iter()
            .all(|r| r["account"] == "codex@work" && r["account_id"] == "acct-work"),
        "codex@work history must return only work records: {work_hist}"
    );
    assert_eq!(work_hist["events"][0]["percentage"], 50, "{work_hist}");

    // `rimz accounts show codex --json` with exported CODEX_HOME must populate each row's
    // `quota_week` from its own identity.
    let rows: Value = serde_json::from_str(&succeeded(&run_with_exported_work(&[
        "show", "codex", "--json",
    ])))
    .unwrap();
    let find_row = |account: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == account)
            .unwrap_or_else(|| panic!("missing {account} in {rows}"))
    };
    assert_eq!(
        find_row("codex@default")["quota_week"]["refilled_percentage"],
        20,
        "{rows}"
    );
    assert_eq!(
        find_row("codex@work")["quota_week"]["refilled_percentage"],
        50,
        "{rows}"
    );
}

#[test]
fn accounts_list_and_show_json_emit_projected_window_readings_without_changing_windows() {
    use jiff::{SignedDuration, Timestamp};
    use rimz::agents::account::{AccountUsageKey, RateLimitCacheEntry, RateLimitsCache};
    use rimz::agents::context::WindowSource;
    use rimz::agents::{AgentRateLimits, RateLimitWindow};
    use rimz::ids::LoginKey;

    let env = Env::new();
    let work_claude = env.rimz_home().join("accounts/claude/work");
    let idle_codex = env.rimz_home().join("accounts/codex/idle");
    std::fs::create_dir_all(&work_claude).unwrap();
    std::fs::create_dir_all(&idle_codex).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        format!(
            "[accounts.claude.work]\nhome = '{}'\n[accounts.codex.idle]\nhome = '{}'\n",
            work_claude.display(),
            idle_codex.display(),
        ),
    )
    .unwrap();

    let now = Timestamp::now()
        .round(jiff::Unit::Second)
        .expect("whole second");
    let now_ms = now.as_millisecond().max(0) as u64;
    let at = |secs: i64| now + SignedDuration::from_secs(secs);
    let win = |mins, used, resets_at, observed_at| RateLimitWindow {
        duration_mins: Some(mins),
        used_percentage: used,
        resets_at,
        observed_at: Some(observed_at),
        source: WindowSource::Authoritative,
        ..Default::default()
    };

    let accounts_cache_path = env.runtime_paths().shared_accounts_path();
    std::fs::create_dir_all(accounts_cache_path.parent().unwrap()).unwrap();
    let logged_in_entry = |plan: &str| {
        json!({
            "probed_at_ms": now_ms,
            "ok": true,
            "login": "logged_in",
            "login_at_ms": now_ms,
            "account": { "plan": plan, "metered": true }
        })
    };
    std::fs::write(
        &accounts_cache_path,
        serde_json::to_vec(&json!({
            "logins": {
                "claude@default": logged_in_entry("pro"),
                "claude@work": logged_in_entry("max_5x"),
                "codex@default": logged_in_entry("plus"),
                "codex@idle": logged_in_entry("plus"),
                "antigravity@default": logged_in_entry("pro"),
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut rl_cache = RateLimitsCache {
        refreshed_at_ms: now_ms,
        ..Default::default()
    };
    let insert = |cache: &mut RateLimitsCache, key: &str, windows: Vec<RateLimitWindow>| {
        let login: LoginKey = key.parse().unwrap();
        cache.entries.insert(
            AccountUsageKey::from(login),
            RateLimitCacheEntry {
                limits: AgentRateLimits { windows },
                ..Default::default()
            },
        );
    };
    let claude_5h_reset = at(2 * 3_600);
    let claude_7d_reset = at(4 * 86_400);
    let ag_7d_reset = at(3 * 86_400);
    // claude@default: active running 5h + lifted 7d.
    insert(
        &mut rl_cache,
        "claude@default",
        vec![
            win(300, Some(35), Some(claude_5h_reset), at(-60)),
            RateLimitWindow {
                lifted: true,
                ..win(10_080, None, None, at(-60))
            },
        ],
    );
    // claude@work: lapsed 5h + active 7d (panel rolls 5h to `ready`, projection says `lapsed`).
    insert(
        &mut rl_cache,
        "claude@work",
        vec![
            win(300, Some(100), Some(at(-300)), at(-3_600)),
            win(10_080, Some(20), Some(claude_7d_reset), at(-3_600)),
        ],
    );
    // codex@default: fresh not-started 5h + Codex placeholder 7d.
    insert(
        &mut rl_cache,
        "codex@default",
        vec![
            win(300, Some(1), Some(at(-10 + 5 * 3_600)), at(-10)),
            win(10_080, Some(99), None, at(-10)),
        ],
    );
    // codex@idle: lapsed 7d wipes `windows` to `unknown`, while `window_readings` projects both.
    insert(
        &mut rl_cache,
        "codex@idle",
        vec![
            win(300, Some(50), Some(at(-7_200)), at(-10_800)),
            win(10_080, Some(80), Some(at(-120)), at(-10_800)),
        ],
    );
    // antigravity@default: spent 7d + bare 5h.
    insert(
        &mut rl_cache,
        "antigravity@default",
        vec![
            win(300, None, None, at(-60)),
            win(10_080, Some(100), Some(ag_7d_reset), at(-60)),
        ],
    );
    env.publish_rate_limits(&rl_cache);

    let list_rows: Value =
        serde_json::from_str(&succeeded(&accounts(&env, &["list", "--json"]))).unwrap();
    let find_row = |rows: &Value, account: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["account"] == account)
            .unwrap_or_else(|| panic!("missing {account} in {rows}"))
            .clone()
    };

    let cl_def = find_row(&list_rows, "claude@default");
    let cl_work = find_row(&list_rows, "claude@work");
    let cx_def = find_row(&list_rows, "codex@default");
    let cx_idle = find_row(&list_rows, "codex@idle");
    let ag_def = find_row(&list_rows, "antigravity@default");
    let grok_def = find_row(&list_rows, "grok@default");

    // Existing raw `windows` array keeps its exact contract.
    let ag_raw_5h = ag_def["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["duration_mins"] == 300)
        .expect("antigravity raw 5h");
    assert_eq!(ag_raw_5h["state"], "unknown", "{ag_def}");
    assert!(ag_raw_5h.get("remaining_percentage").is_none(), "{ag_def}");
    let cx_idle_raw_7d = cx_idle["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["duration_mins"] == 10_080)
        .expect("codex@idle raw 7d");
    assert_eq!(cx_idle_raw_7d["state"], "unknown", "{cx_idle}");

    assert_eq!(
        vec![
            ("claude@default", cl_def["window_readings"].clone()),
            ("claude@work", cl_work["window_readings"].clone()),
            ("codex@default", cx_def["window_readings"].clone()),
            ("codex@idle", cx_idle["window_readings"].clone()),
            ("antigravity@default", ag_def["window_readings"].clone()),
            ("grok@default", grok_def["window_readings"].clone()),
        ],
        vec![
            (
                "claude@default",
                json!({
                    "5h": {
                        "remaining_percentage": 65,
                        "resets_at": claude_5h_reset.to_string(),
                        "lifted": false,
                        "clock": "running",
                    },
                    "7d": {
                        "remaining_percentage": 100,
                        "resets_at": null,
                        "lifted": true,
                        "clock": null,
                    },
                }),
            ),
            (
                "claude@work",
                json!({
                    "5h": {
                        "remaining_percentage": 100,
                        "resets_at": null,
                        "lifted": false,
                        "clock": "lapsed",
                    },
                    "7d": {
                        "remaining_percentage": 80,
                        "resets_at": claude_7d_reset.to_string(),
                        "lifted": false,
                        "clock": "running",
                    },
                }),
            ),
            (
                "codex@default",
                json!({
                    "5h": {
                        "remaining_percentage": 100,
                        "resets_at": null,
                        "lifted": false,
                        "clock": "not_started",
                    },
                    "7d": {
                        "remaining_percentage": 100,
                        "resets_at": null,
                        "lifted": false,
                        "clock": "not_started",
                    },
                }),
            ),
            (
                "codex@idle",
                json!({
                    "5h": {
                        "remaining_percentage": 100,
                        "resets_at": null,
                        "lifted": false,
                        "clock": "lapsed",
                    },
                    "7d": {
                        "remaining_percentage": 100,
                        "resets_at": null,
                        "lifted": false,
                        "clock": "lapsed",
                    },
                }),
            ),
            (
                "antigravity@default",
                json!({
                    "5h": {
                        "remaining_percentage": 0,
                        "resets_at": null,
                        "lifted": false,
                        "clock": null,
                    },
                    "7d": {
                        "remaining_percentage": 0,
                        "resets_at": ag_7d_reset.to_string(),
                        "lifted": false,
                        "clock": "running",
                    },
                }),
            ),
            ("grok@default", json!({ "5h": null, "7d": null })),
        ]
    );

    // `rimz accounts show <account> --json` emits the same `window_readings` contract.
    let show_rows: Value = serde_json::from_str(&succeeded(&accounts(
        &env,
        &["show", "antigravity@default", "--json"],
    )))
    .unwrap();
    assert_eq!(
        find_row(&show_rows, "antigravity@default")["window_readings"],
        ag_def["window_readings"]
    );
}
