//! RimZ's MCP server entry, its grant, and the `mcps` allowlist, through the
//! launch compiler, on Claude, Codex, Antigravity, OpenCode, Pi, Grok, and a kind that takes
//! neither.

use super::*;

struct Room {
    project: tempfile::TempDir,
    runtime: RuntimePaths,
    state: StatePaths,
    ambient: BTreeMap<String, String>,
}

impl Room {
    fn new() -> Self {
        let project = tempfile::tempdir().unwrap();
        let id = crate::WorkspaceId::from_project_root(project.path());
        let runtime = RuntimePaths::under(id.clone(), project.path()).unwrap();
        let state = StatePaths::under(id, project.path()).unwrap();
        let home = project.path().join("home");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        let plugin = home.join(".gemini/config/plugins/rimz");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(
            plugin.join("plugin.json"),
            r#"{"name":"rimz","author":"RimZ"}"#,
        )
        .unwrap();
        let ambient = BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            (
                "CLAUDE_CONFIG_DIR".into(),
                home.join(".claude").display().to_string(),
            ),
            (
                "CODEX_HOME".into(),
                home.join(".codex").display().to_string(),
            ),
            ("RIMZ_MCP_PROBE".into(), "1".into()),
        ]);
        Self {
            project,
            runtime,
            state,
            ambient,
        }
    }

    fn codex_config(&self, name: &str, text: &str) {
        std::fs::write(Path::new(&self.ambient["CODEX_HOME"]).join(name), text).unwrap();
    }

    fn compile(&self, machine: &str, request: &ExecRequest) -> LaunchPlan {
        self.compile_at(machine, request, Isolation::Host)
    }

    fn compile_at(&self, machine: &str, request: &ExecRequest, isolation: Isolation) -> LaunchPlan {
        self.compile_config(&toml::from_str(machine).unwrap(), request, isolation)
    }

    fn compile_config(
        &self,
        machine: &crate::config::MachineConfig,
        request: &ExecRequest,
        isolation: Isolation,
    ) -> LaunchPlan {
        let effective = crate::config::effective::load_with_roots(
            machine,
            self.project.path(),
            self.project.path(),
        )
        .unwrap();
        compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request,
            cwd: self.project.path(),
            project_root: self.project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &self.runtime,
            state: &self.state,
            effective: Some(&effective),
            machine,
            accounts: &machine.accounts,
            isolation,
            bwrap: None,
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &self.ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
        .unwrap()
    }
}

fn launch(kind: &str, mcps: Option<&[&str]>, args: &[&str]) -> ExecRequest {
    let mut request = request(
        kind,
        ExecAction::Launch {
            prompt: Some("go".into()),
            extra_args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        },
    );
    request.mcps = mcps.map(|names| names.iter().map(|name| name.parse().unwrap()).collect());
    request
}

fn switches(routine: bool, tools: bool) -> String {
    format!("[agents]\nallow-routine-rimz = {routine}\nrimz-mcp-server = {tools}\n")
}

fn flag_values<'a>(argv: &'a [String], flag: &str) -> Vec<&'a str> {
    argv.windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_str())
        .collect()
}

/// The Claude `--mcp-config` entry for `rimz`, and the next argument after it
/// (empty at the end of the argv).
fn claude_entry(argv: &[String]) -> Option<(serde_json::Value, &str)> {
    let index = argv.iter().position(|arg| arg == "--mcp-config")?;
    let config: serde_json::Value = serde_json::from_str(&argv[index + 1]).unwrap();
    Some((
        config["mcpServers"]["rimz"].clone(),
        argv.get(index + 2).map_or("", String::as_str),
    ))
}

fn claude_settings(argv: &[String]) -> serde_json::Value {
    flag_values(argv, "--settings")
        .last()
        .map_or(serde_json::json!({}), |value| {
            serde_json::from_str(value).unwrap()
        })
}

fn granted(settings: &serde_json::Value) -> bool {
    settings["permissions"]["allow"]
        .as_array()
        .is_some_and(|allow| allow.contains(&serde_json::json!("mcp__rimz__*")))
}

fn allowlist(settings: &serde_json::Value) -> Option<Vec<String>> {
    settings.get("allowedMcpServers").map(|list| {
        list.as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["serverName"].as_str().unwrap().to_owned())
            .collect()
    })
}

/// Every Codex `-c` override, parsed as `key = value` TOML.
fn codex_overrides(argv: &[String]) -> Vec<toml::Table> {
    flag_values(argv, "-c")
        .into_iter()
        .filter(|value| value.starts_with("mcp_servers"))
        .map(|value| value.parse::<toml::Table>().unwrap())
        .collect()
}

fn codex_entry(argv: &[String]) -> Option<toml::Table> {
    let entry: toml::Table = codex_overrides(argv)
        .into_iter()
        .filter_map(|table| table.get("mcp_servers")?.get("rimz")?.as_table().cloned())
        .flatten()
        .collect();
    (!entry.is_empty()).then_some(entry)
}

/// The servers a Codex launch switches off.
fn codex_disabled(argv: &[String]) -> Vec<String> {
    codex_overrides(argv)
        .into_iter()
        .filter_map(|table| table.get("mcp_servers")?.as_table().cloned())
        .flatten()
        .filter(|(name, entry)| name != "rimz" && entry.get("enabled") == Some(&false.into()))
        .map(|(name, _)| name)
        .collect()
}

#[test]
fn claude_entry_carries_the_room_link_and_the_grant_follows_the_switch() {
    let room = Room::new();
    let argv = room
        .compile(&switches(true, true), &launch("claude", None, &[]))
        .process()
        .provider_argv
        .clone();
    let (entry, next) = claude_entry(&argv).expect("entry by default");
    assert_eq!(entry["command"], "/bin/rimz");
    // A solo launch is served every group a list may name, so the board is not among them.
    assert_eq!(
        entry["args"],
        serde_json::json!(crate::mcp::catalog::serve_args(
            &crate::mcp::catalog::Capability::LISTED
        ))
    );
    assert!(next.starts_with('-'), "{argv:?}");
    std::fs::create_dir_all(room.state.room_bin.parent().unwrap()).unwrap();
    std::fs::write(&room.state.room_bin, "").unwrap();
    for routine in [true, false] {
        let argv = room
            .compile(&switches(routine, true), &launch("claude", None, &[]))
            .process()
            .provider_argv
            .clone();
        let (entry, next) = claude_entry(&argv).unwrap();
        assert_eq!(entry["command"], room.state.room_bin.display().to_string());
        assert!(next.starts_with('-'), "{argv:?}");
        let settings = claude_settings(&argv);
        assert_eq!(granted(&settings), routine, "{settings}");
        assert_eq!(allowlist(&settings), None);
    }
}

/// `--mcp-config` takes several values, so no positional may follow its
/// value on any action: a passthrough `hello` stays the positional it was.
#[test]
fn claude_entry_is_never_followed_by_a_passthrough_positional() {
    let room = Room::new();
    let passthrough = || vec!["hello".to_owned()];
    for action in [
        ExecAction::Launch {
            prompt: None,
            extra_args: passthrough(),
        },
        ExecAction::Launch {
            prompt: Some("go".into()),
            extra_args: passthrough(),
        },
        ExecAction::Pick {
            extra_args: passthrough(),
        },
        ExecAction::Resume {
            session_id: "11111111-2222-3333-4444-555555555555".into(),
            extra_args: passthrough(),
        },
        ExecAction::Fork {
            session_id: "11111111-2222-3333-4444-555555555555".into(),
            extra_args: passthrough(),
        },
    ] {
        let argv = room
            .compile(&switches(true, true), &request("claude", action))
            .process()
            .provider_argv
            .clone();
        let (_, next) = claude_entry(&argv).expect("an entry");
        assert!(next.is_empty() || next.starts_with('-'), "{argv:?}");
        assert!(argv.iter().any(|arg| arg == "hello"), "{argv:?}");
    }
}

#[test]
fn claude_mcps_lists_become_only_args_and_the_exact_allowlist() {
    let room = Room::new();
    let tools = ["--tools", "Bash"];
    let argv = |machine: &str, mcps: Option<&[&str]>| {
        room.compile(machine, &launch("claude", mcps, &tools))
            .process()
            .provider_argv
            .clone()
    };
    let unlisted = argv(&switches(true, true), None);
    assert!(!unlisted.iter().any(|arg| arg == "--strict-mcp-config"));
    assert_eq!(allowlist(&claude_settings(&unlisted)), None);

    let listed = argv(
        &switches(true, true),
        Some(&["rimz-lsp", "github", "rimz-notes"]),
    );
    let (entry, _) = claude_entry(&listed).unwrap();
    assert_eq!(
        entry["args"],
        serde_json::json!(["mcp", "serve", "--only", "rimz-lsp", "--only", "rimz-notes"])
    );
    assert!(!listed.iter().any(|arg| arg == "--strict-mcp-config"));
    assert_eq!(
        allowlist(&claude_settings(&listed)),
        Some(vec!["rimz".to_owned(), "github".to_owned()])
    );

    let cleared = argv(&switches(true, true), Some(&[]));
    assert_eq!(claude_entry(&cleared), None);
    assert!(!granted(&claude_settings(&cleared)));
    assert_eq!(allowlist(&claude_settings(&cleared)), Some(Vec::new()));

    let off = argv(&switches(true, false), Some(&["github"]));
    assert_eq!(claude_entry(&off), None);
    assert!(!granted(&claude_settings(&off)));
    assert_eq!(
        allowlist(&claude_settings(&off)),
        Some(vec!["github".to_owned()])
    );
    assert_eq!(claude_entry(&argv(&switches(true, false), None)), None);
}

/// A launch that hands over RimZ's server adds `ToolSearch` once to the `--tools` it rendered
/// from the profile, code mode on or off, so Claude keeps deferring the server's tools; a
/// raw `--tools` and a launch without the server stay as written.
#[test]
fn claude_rendered_tools_gain_tool_search_when_the_server_is_handed_over() {
    let room = Room::new();
    let argv = |server: bool, rendered: Option<&[&str]>, args: &[&str], code_mode| {
        let mut request = launch("claude", None, args);
        request.tools = rendered.map(|tools| tools.iter().map(|tool| (*tool).to_owned()).collect());
        request.identity.params.code_mode = code_mode;
        let argv = room
            .compile(&switches(true, server), &request)
            .process()
            .provider_argv
            .clone();
        flag_values(&argv, "--tools")
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let bash = Some(&["Bash"][..]);
    for (server, rendered, args, code_mode, want) in [
        (
            true,
            bash,
            &["--tools", "Bash"][..],
            None,
            &["Bash,ToolSearch"][..],
        ),
        (
            true,
            bash,
            &["--tools", "Bash,REPL,Poll"],
            Some(true),
            &["Bash,REPL,Poll,ToolSearch"],
        ),
        (
            true,
            Some(&["Bash", "ToolSearch"]),
            &["--tools", "Bash,ToolSearch"],
            None,
            &["Bash,ToolSearch"],
        ),
        (
            true,
            bash,
            &["--tools", "Bash", "--tools", "Read"],
            None,
            &["Bash,ToolSearch", "Read"],
        ),
        (false, bash, &["--tools", "Bash"], None, &["Bash"]),
        (true, None, &["--tools", "Bash"], None, &["Bash"]),
    ] {
        assert_eq!(
            argv(server, rendered, args, code_mode),
            want,
            "server {server}, rendered {rendered:?}, args {args:?}, code mode {code_mode:?}"
        );
    }
}

#[test]
fn codex_entry_names_the_spawn_env_and_approval_follows_the_switch() {
    let room = Room::new();
    for (routine, approval) in [(true, "approve"), (false, "prompt")] {
        let plan = room.compile(&switches(routine, true), &launch("codex", None, &[]));
        let entry = codex_entry(&plan.process().provider_argv).expect("entry by default");
        assert_eq!(entry["command"].as_str(), Some("/bin/rimz"));
        assert_eq!(
            entry["args"],
            toml::Value::try_from(
                [
                    crate::mcp::catalog::serve_args(&crate::mcp::catalog::Capability::LISTED),
                    vec!["--parent-env".to_owned()],
                ]
                .concat()
            )
            .unwrap()
        );
        assert_eq!(entry["tool_timeout_sec"].as_integer(), Some(600));
        assert_eq!(
            entry["default_tools_approval_mode"].as_str(),
            Some(approval)
        );
        let names: Vec<_> = entry["env_vars"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        for name in plan.process().env.keys().map(String::as_str).chain([
            "RIMZ_MCP_PROBE",
            "HOME",
            crate::config::Isolation::SCOPED_HOST_PATHS_ENV,
            crate::config::Isolation::HOST_MNT_NS_ENV,
            crate::sandbox::HOST_RELAY_ENV,
        ]) {
            assert!(names.contains(&name), "{name} missing from {names:?}");
        }
    }
    let argv = room
        .compile(
            &switches(true, true),
            &launch("codex", Some(&["rimz-watch"]), &[]),
        )
        .process()
        .provider_argv
        .clone();
    assert_eq!(
        codex_entry(&argv).unwrap()["args"],
        toml::Value::try_from(["mcp", "serve", "--only", "rimz-watch", "--parent-env"]).unwrap()
    );
    for (machine, mcps) in [
        (switches(true, false), None),
        (switches(true, true), Some(&[][..])),
    ] {
        let plan = room.compile(&machine, &launch("codex", mcps, &[]));
        assert_eq!(codex_entry(&plan.process().provider_argv), None);
    }
}

#[test]
fn codex_mcps_lists_disable_only_the_unlisted_servers_the_account_configures() {
    let room = Room::new();
    room.codex_config(
        "config.toml",
        "[mcp_servers.github]\ncommand = 'gh'\n[mcp_servers.\"my.server\"]\ncommand = 'x'\n[mcp_servers.keep]\ncommand = 'k'\n[mcp_servers.rimz-lsp]\ncommand = 'l'\n",
    );
    room.codex_config("work.config.toml", "[mcp_servers.chosen]\ncommand = 'c'\n");
    let disabled = |mcps: Option<&[&str]>, args: &[&str]| {
        let plan = room.compile(&switches(true, true), &launch("codex", mcps, args));
        let mut names = codex_disabled(&plan.process().provider_argv);
        names.sort();
        names
    };
    assert_eq!(disabled(None, &[]), Vec::<String>::new());
    assert_eq!(
        disabled(Some(&["keep", "absent", "rimz-lsp"]), &[]),
        ["github", "my.server", "rimz-lsp"]
    );
    assert_eq!(
        disabled(Some(&["keep", "rimz-lsp:always"]), &[]),
        ["github", "my.server", "rimz-lsp"]
    );
    assert_eq!(
        disabled(Some(&["keep"]), &["--profile", "work"]),
        ["chosen", "github", "my.server", "rimz-lsp"]
    );
    assert_eq!(
        disabled(Some(&["keep"]), &["-pwork"]),
        ["chosen", "github", "my.server", "rimz-lsp"]
    );
    assert_eq!(
        disabled(Some(&[]), &[]),
        ["github", "keep", "my.server", "rimz-lsp"]
    );
    let plan = room.compile(&switches(true, true), &launch("codex", Some(&[]), &[]));
    assert_eq!(codex_entry(&plan.process().provider_argv), None);

    room.codex_config("config.toml", "[mcp_servers.github\n");
    let plan = room.compile(
        &switches(true, true),
        &launch("codex", Some(&["keep", "github:always"]), &[]),
    );
    assert_eq!(
        codex_disabled(&plan.process().provider_argv),
        Vec::<String>::new()
    );
    // The switch-off failure is not about a mark, so it still warns; the mark it leaves
    // unapplied reaches only explain.
    let warnings = mcp_warnings(&plan);
    assert!(
        matches!(&warnings[..], [warning] if warning.starts_with(
            "the profile's mcps list switches off none of the account's Codex MCP servers: "
        ) && warning.contains("config.toml")),
        "{warnings:?}"
    );
    let unapplied = unapplied(&plan);
    assert!(
        matches!(&unapplied[..], [mark] if mark.starts_with(
            "the mcps entry `github:always` is not applied: "
        ) && mark.contains("config.toml")),
        "{unapplied:?}"
    );
}

#[test]
fn other_kinds_get_no_entry_and_a_warning_for_a_list() {
    let room = Room::new();
    for mcps in [None, Some(&["github"][..])] {
        let plan = room.compile(&switches(true, true), &launch("amp", mcps, &[]));
        assert!(
            !plan
                .process()
                .provider_argv
                .iter()
                .any(|arg| arg.contains("mcp")),
            "{:?}",
            plan.process().provider_argv
        );
        let warnings = mcp_warnings(&plan);
        let expected: &[&str] = if mcps.is_some() {
            &[
                "amp takes no per-launch MCP servers; the profile's mcps list is not applied and the agent loads its MCP servers as usual",
            ]
        } else {
            &[]
        };
        assert_eq!(warnings, expected);
    }
}

/// The composed `OPENCODE_CONFIG_CONTENT` of an OpenCode launch, as JSON.
fn opencode_config(plan: &LaunchPlan) -> Option<serde_json::Value> {
    plan.process()
        .env
        .get("OPENCODE_CONFIG_CONTENT")
        .map(|raw| serde_json::from_str(raw).unwrap())
}

/// An OpenCode launch takes RimZ's server as Claude, Codex, and Antigravity do: a `rimz` record
/// in its composed inline config whose command is the room's rimz link and whose `--only`
/// names exactly the served capabilities, within the child limits; a list applies
/// without the unsupported warning, the grant follows the switch, a rewritten prompt says
/// `mcp(x)`, and the scoped view keeps a served capability's skill beside its tools.
#[test]
fn opencode_serves_through_its_inline_config_within_the_child_limits() {
    let room = Room::new();
    let command = |plan: &LaunchPlan| {
        opencode_config(plan).map(|config| config["mcp"]["servers"]["rimz"]["command"].clone())
    };
    let peer = room.compile(&switches(true, true), &launch("opencode", None, &[]));
    assert_eq!(
        command(&peer),
        Some(serde_json::json!(
            [
                vec!["/bin/rimz".to_owned()],
                crate::mcp::catalog::serve_args(&crate::mcp::catalog::Capability::LISTED),
            ]
            .concat()
        ))
    );
    let actions: Vec<_> = opencode_config(&peer).unwrap()["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rule| {
            assert_eq!(
                (&rule["resource"], &rule["effect"]),
                (&"*".into(), &"allow".into())
            );
            rule["action"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(
        actions,
        [
            "rimz_lsp",
            "rimz_shell",
            "rimz_watch",
            "rimz_subagent",
            "rimz_agent",
            "rimz_team",
            "rimz_workflow",
            "rimz_schedule",
            "rimz_message",
            "rimz_ask",
            "rimz_tasks",
            "rimz_join",
            "rimz_stop",
            "rimz_self_stop",
            "rimz_self_compact",
            "rimz_self_molt",
            "rimz_notes",
            "rimz_guide",
        ]
    );
    let ungranted = room.compile(&switches(false, true), &launch("opencode", None, &[]));
    assert!(
        opencode_config(&ungranted)
            .unwrap()
            .get("permissions")
            .is_none()
    );

    let mut child = launch("opencode", None, &[]);
    child.subagent = true;
    let child_limited = serde_json::json!([
        "/bin/rimz",
        "mcp",
        "serve",
        "--only",
        "rimz-lsp",
        "--only",
        "rimz-shell",
        "--only",
        "rimz-watch",
        "--only",
        "rimz-workflow",
        "--only",
        "rimz-message",
        "--only",
        "rimz-control",
        "--only",
        "rimz-notes"
    ]);
    assert_eq!(
        command(&room.compile(&switches(true, true), &child)),
        Some(child_limited)
    );

    let listed = room.compile(
        &switches(true, true),
        &launch("opencode", Some(&["rimz-lsp", "github"]), &[]),
    );
    assert_eq!(mcp_warnings(&listed), Vec::<String>::new());
    assert_eq!(
        command(&listed),
        Some(serde_json::json!([
            "/bin/rimz",
            "mcp",
            "serve",
            "--only",
            "rimz-lsp"
        ]))
    );
    assert_eq!(
        opencode_config(&listed).unwrap()["policies"],
        serde_json::json!([
            {"action": "integration.use", "resource": "mcp:*", "effect": "deny"},
            {"action": "integration.use", "resource": "mcp:rimz", "effect": "allow"},
            {"action": "integration.use", "resource": "mcp:github", "effect": "allow"},
        ])
    );

    let off = room.compile(&switches(true, false), &launch("opencode", None, &[]));
    assert_eq!(opencode_config(&off), None);
    assert!(off.mcp_capabilities.is_empty());

    let rewritten = room.project.path().join("rewritten.md");
    std::fs::write(&rewritten, "Use rimz(lsp) here.\n").unwrap();
    let mut prompted = launch("opencode", None, &[]);
    prompted.system_prompt_file = Some(rewritten.into());
    let plan = room.compile(&switches(true, true), &prompted);
    assert_eq!(
        plan.prompt.composed.as_deref(),
        Some("Use mcp(lsp) here.\n")
    );

    let mut granted = launch("opencode", None, &[]);
    granted.rimz_capabilities = Some(vec!["rimz-lsp".parse().unwrap()]);
    let scoped = room.compile_at(&switches(true, true), &granted, Isolation::Scoped);
    assert_eq!(
        scoped.mcp_capabilities,
        [crate::mcp::catalog::Capability::Lsp]
    );
    assert_eq!(scoped.hidden_skills, Vec::<&str>::new());
}

/// Antigravity takes RimZ's server from the plugin's entry, so every launch that serves sets
/// `RIMZ_MCP_SERVE` and `RIMZ_MCP_CWD`, a fresh launch with or without a system prompt and
/// a resume alike, and its agent file carries only the list over the user's servers. A launch
/// that serves nothing, on any provider, removes and unsets both even when its caller's
/// environment carries them.
#[test]
fn antigravity_serves_through_the_launch_env_and_its_agent_file_lists_only_user_servers() {
    let mut room = Room::new();
    room.ambient
        .insert("RIMZ_MCP_SERVE".into(), "rimz-notes:always".into());
    room.ambient.insert("RIMZ_MCP_CWD".into(), "/caller".into());
    let prompted = |mut request: ExecRequest| {
        request.system_prompt_file = Some(crate::config::PromptSource::Text {
            origin: room.project.path().join("antigravity.md"),
            text: "Base.\n".to_owned(),
        });
        request
    };
    let mcp_lines = |plan: &LaunchPlan| {
        let file = plan
            .agent_file
            .as_ref()
            .expect("a fresh launch plans a file");
        let text = String::from_utf8(file.bytes.clone()).unwrap();
        let lines: Vec<String> = text
            .lines()
            .filter(|line| line.starts_with("inheritMcp: ") || line.starts_with("mcpServers: "))
            .map(str::to_owned)
            .collect();
        lines
    };
    let no_mcp_argv = |plan: &LaunchPlan| {
        let argv = &plan.process().provider_argv;
        assert!(
            !argv
                .iter()
                .enumerate()
                .any(|(i, arg)| arg.contains("mcp") && !(i > 0 && argv[i - 1] == "--settings")),
            "{argv:?}"
        );
        for value in flag_values(argv, "--settings") {
            let doc: serde_json::Value = serde_json::from_str(value).unwrap();
            assert!(doc.get("mcpServers").is_none(), "{doc}");
            assert!(doc.get("allowedMcpServers").is_none(), "{doc}");
        }
    };
    let cwd = room.project.path().display().to_string();
    let serves = |plan: &LaunchPlan, value: &str| {
        let process = plan.process();
        assert_eq!(
            process.env.get("RIMZ_MCP_SERVE").map(String::as_str),
            Some(value)
        );
        assert_eq!(process.env.get("RIMZ_MCP_CWD"), Some(&cwd));
        assert!(!process.unset.contains("RIMZ_MCP_SERVE"));
        assert!(!process.unset.contains("RIMZ_MCP_CWD"));
    };
    let serves_nothing = |plan: &LaunchPlan| {
        let process = plan.process();
        for key in ["RIMZ_MCP_SERVE", "RIMZ_MCP_CWD"] {
            assert!(!process.env.contains_key(key), "{key}: {:?}", process.env);
            assert!(process.unset.contains(key), "{key}: {:?}", process.unset);
        }
    };
    let all = "rimz-lsp,rimz-shell,rimz-watch,rimz-subagents,rimz-agents,rimz-teams,rimz-workflow,rimz-loop,rimz-message,rimz-ask,rimz-control,rimz-notes";

    let limited = prompted(launch("antigravity", Some(&["rimz-lsp", "github"]), &[]));
    let plan = room.compile(&switches(true, true), &limited);
    assert_eq!(
        mcp_lines(&plan),
        ["inheritMcp: false", r#"mcpServers: [{"name": "github"}]"#]
    );
    serves(&plan, "rimz-lsp");
    assert_eq!(
        plan.mcp_capabilities,
        [crate::mcp::catalog::Capability::Lsp]
    );
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    no_mcp_argv(&plan);

    let plan = room.compile(
        &switches(true, true),
        &prompted(launch("antigravity", None, &[])),
    );
    assert_eq!(mcp_lines(&plan), Vec::<String>::new());
    serves(&plan, all);
    assert_eq!(
        plan.mcp_capabilities,
        crate::mcp::catalog::Capability::LISTED.to_vec()
    );

    let plan = room.compile(&switches(true, false), &limited);
    assert_eq!(
        mcp_lines(&plan),
        ["inheritMcp: false", r#"mcpServers: [{"name": "github"}]"#]
    );
    assert!(plan.mcp_capabilities.is_empty());
    serves_nothing(&plan);

    // A capability's own mark wins over the `rimz` mark, which every other served capability
    // takes. A marked user server keeps its name-only item, its mark unapplied.
    let marked = prompted(launch(
        "antigravity",
        Some(&["rimz:deferred", "rimz-lsp:always", "github:always"]),
        &[],
    ));
    let marks = "rimz-lsp:always,rimz-shell:deferred,rimz-watch:deferred,rimz-subagents:deferred,\
                 rimz-agents:deferred,rimz-teams:deferred,rimz-workflow:deferred,\
                 rimz-loop:deferred,rimz-message:deferred,rimz-ask:deferred,rimz-control:deferred,\
                 rimz-notes:deferred";
    let plan = room.compile(&switches(true, true), &marked);
    assert_eq!(
        mcp_lines(&plan),
        ["inheritMcp: false", r#"mcpServers: [{"name": "github"}]"#]
    );
    serves(&plan, marks);
    let github = "the mcps entry `github:always` is not applied: Antigravity takes a load mode only for RimZ's capabilities";
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    assert_eq!(unapplied(&plan), [github]);
    let plan = room.compile(&switches(true, false), &marked);
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    assert_eq!(
        unapplied(&plan),
        [
            "the mcps entry `rimz:deferred` is not applied: RimZ's MCP server is off for this launch",
            "the mcps entry `rimz-lsp:always` is not applied: RimZ's MCP server is off for this launch",
            github,
        ]
    );
    serves_nothing(&plan);

    let mut resumed = marked.clone();
    resumed.action = ExecAction::Resume {
        session_id: "conversation".to_owned(),
        extra_args: Vec::new(),
    };
    let plan = room.compile(&switches(true, true), &resumed);
    assert!(plan.agent_file.is_none());
    // A resume composes no agent file, so nothing reports a mark unapplied.
    assert_eq!(unapplied(&plan), Vec::<String>::new());
    serves(&plan, marks);
    assert_eq!(
        plan.mcp_capabilities,
        crate::mcp::catalog::Capability::LISTED.to_vec()
    );
    no_mcp_argv(&plan);

    for (mcps, value) in [
        (None, all),
        (Some(&["*"][..]), all),
        (
            Some(&["*", "rimz-lsp:always"]),
            "rimz-lsp:always,rimz-shell,rimz-watch,rimz-subagents,rimz-agents,rimz-teams,rimz-workflow,rimz-loop,rimz-message,rimz-ask,rimz-control,rimz-notes",
        ),
    ] {
        let plan = room.compile(&switches(true, true), &launch("antigravity", mcps, &[]));
        assert!(plan.agent_file.is_none());
        serves(&plan, value);
        assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
        no_mcp_argv(&plan);
    }

    let plan = room.compile(
        &switches(true, true),
        &launch("antigravity", Some(&[]), &[]),
    );
    serves_nothing(&plan);
    for kind in ["claude", "codex", "opencode"] {
        let plan = room.compile(&switches(true, true), &launch(kind, None, &[]));
        serves_nothing(&plan);
    }
}

/// The launch variables a Pi launch hands its installed extension to serve RimZ: the selection
/// and cwd, then the registration's exposure fields.
const PI_KEYS: [&str; 3] = ["RIMZ_MCP_SERVE", "RIMZ_MCP_CWD", "RIMZ_PI_MCP_EXPOSURE"];

/// The codemode-`only` switch a Pi launch sets, which follows code mode and not the server.
fn codemode_only(plan: &LaunchPlan) -> Option<&str> {
    plan.process()
        .env
        .get("RIMZ_PI_CODEMODE_ONLY")
        .map(String::as_str)
}

/// Each Pi launch variable the plan sets, by name; every one it does not set is also unset.
fn pi_env(plan: &LaunchPlan) -> BTreeMap<&'static str, String> {
    let process = plan.process();
    PI_KEYS
        .into_iter()
        .filter_map(|key| match process.env.get(key) {
            Some(value) => {
                assert!(!process.unset.contains(key), "{key}: {:?}", process.unset);
                Some((key, value.clone()))
            }
            None => {
                assert!(process.unset.contains(key), "{key}: {:?}", process.unset);
                None
            }
        })
        .collect()
}

/// Pi serves from its installed extension through the launch env, on a fresh launch and a
/// resume alike. The exposure fields follow the served marks (the capability's own over the
/// `rimz` entry's): `:always` is `direct`, `:deferred` is `deferred`, and an unmarked tool
/// keeps Pi's default except under `code-mode off`, where the whole server is `deferred`. The
/// `rimz` mark sets the server's exposure, so the tools of no capability follow it too. A launch
/// that serves nothing clears every variable, even one its caller's environment carries.
/// `code-mode on` asks for codemode `only` whether the launch serves or not.
#[test]
fn pi_serves_through_the_launch_env_with_its_exposures() {
    let mut room = Room::new();
    for key in PI_KEYS {
        room.ambient.insert(key.into(), "caller".into());
    }
    let cwd = room.project.path().display().to_string();
    let all = "rimz-lsp,rimz-shell,rimz-watch,rimz-subagents,rimz-agents,rimz-teams,rimz-workflow,rimz-loop,rimz-message,rimz-ask,rimz-control,rimz-notes";
    let compile = |mcps: Option<&[&str]>, code_mode: Option<bool>, tools: bool| {
        let mut request = launch("pi", mcps, &[]);
        request.identity.params.code_mode = code_mode;
        room.compile(&switches(true, tools), &request)
    };
    let served = |serve: &str, exposure: &str| {
        BTreeMap::from([
            ("RIMZ_MCP_SERVE", serve.to_owned()),
            ("RIMZ_MCP_CWD", cwd.clone()),
            ("RIMZ_PI_MCP_EXPOSURE", exposure.to_owned()),
        ])
    };

    let plan = compile(None, None, true);
    assert_eq!(pi_env(&plan), served(all, "{}"));
    assert_eq!(
        plan.mcp_capabilities,
        crate::mcp::catalog::Capability::LISTED.to_vec()
    );
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    assert_eq!(unapplied(&plan), Vec::<String>::new());

    // The list limits the user's servers too, which Pi warns of (tested beside the warning).
    let marked = Some(&["rimz-lsp:always", "rimz-watch"][..]);
    let serve = "rimz-lsp:always,rimz-watch";
    for (code_mode, exposure, only) in [
        (None, r#"{"toolExposure":{"lsp":"direct"}}"#, false),
        (Some(true), r#"{"toolExposure":{"lsp":"direct"}}"#, true),
        (
            Some(false),
            r#"{"exposure":"deferred","toolExposure":{"lsp":"direct"}}"#,
            false,
        ),
    ] {
        let plan = compile(marked, code_mode, true);
        assert_eq!(
            pi_env(&plan),
            served(serve, exposure),
            "code mode {code_mode:?}"
        );
        assert_eq!(codemode_only(&plan), only.then_some("1"));
    }

    // The `rimz` mark sets the server's exposure, which the tools of no group take, over the
    // `code-mode off` default; it covers every served capability without a mark of its own.
    let exposure = |plan: &LaunchPlan| -> serde_json::Value {
        serde_json::from_str(&pi_env(plan)["RIMZ_PI_MCP_EXPOSURE"]).unwrap()
    };
    for (mcps, code_mode, server) in [
        (&["*", "rimz:always"][..], Some(false), "direct"),
        (&["*", "rimz:deferred"], Some(true), "deferred"),
        (&["*", "rimz:always"], None, "direct"),
    ] {
        let plan = compile(Some(mcps), code_mode, true);
        assert_eq!(exposure(&plan)["exposure"], server, "{mcps:?}");
    }
    let mut granted = launch("pi", None, &[]);
    granted.rimz_capabilities = Some(vec![
        "rimz-lsp".parse().unwrap(),
        "rimz:always".parse().unwrap(),
    ]);
    let plan = room.compile(&switches(true, true), &granted);
    assert_eq!(exposure(&plan), serde_json::json!({"exposure": "direct"}));
    let plan = compile(Some(&["*", "rimz:deferred", "rimz-lsp:always"]), None, true);
    assert_eq!(
        exposure(&plan),
        serde_json::json!({"exposure": "deferred", "toolExposure": {"lsp": "direct"}})
    );

    // The server-level exposure is always one a served tool takes, the most common, so Pi's
    // configured exposures are the served ones: with every tool marked, it is the marks', and
    // `code-mode off` adds no `deferred` no tool takes.
    for (mcps, code_mode, fields) in [
        (&["rimz-notes:always"][..], None, r#"{"exposure":"direct"}"#),
        (
            &["rimz-notes:always"],
            Some(false),
            r#"{"exposure":"direct"}"#,
        ),
        (&["rimz-notes:deferred"], None, r#"{"exposure":"deferred"}"#),
        (
            &["rimz-notes:deferred", "rimz-lsp:always"],
            None,
            r#"{"exposure":"direct","toolExposure":{"notes":"deferred"}}"#,
        ),
    ] {
        let plan = compile(Some(mcps), code_mode, true);
        assert_eq!(
            pi_env(&plan)["RIMZ_PI_MCP_EXPOSURE"],
            fields,
            "{mcps:?}, code mode {code_mode:?}"
        );
    }

    for (code_mode, tools) in [(Some(true), true), (None, false), (Some(true), false)] {
        let plan = compile(marked, code_mode, tools);
        assert_eq!(
            codemode_only(&plan),
            (code_mode == Some(true)).then_some("1"),
            "code mode {code_mode:?}, tools {tools}"
        );
        if !tools {
            assert_eq!(pi_env(&plan), BTreeMap::new(), "code mode {code_mode:?}");
            assert!(plan.mcp_capabilities.is_empty());
        }
    }
    assert_eq!(pi_env(&compile(Some(&[]), None, true)), BTreeMap::new());

    let mut resumed = launch("pi", marked, &[]);
    resumed.action = ExecAction::Resume {
        session_id: "session".to_owned(),
        extra_args: Vec::new(),
    };
    let plan = room.compile(&switches(true, true), &resumed);
    assert_eq!(
        pi_env(&plan),
        served(serve, r#"{"toolExposure":{"lsp":"direct"}}"#)
    );

    // `--no-mcp` connects no server, and `--no-extensions` loads no `rimz.ts` to register
    // one, so the launch serves nothing and reaches RimZ through its skills.
    for flag in ["--no-mcp", "--no-extensions", "-ne"] {
        let plan = room.compile_at(
            &switches(true, true),
            &launch("pi", None, &[flag]),
            Isolation::Scoped,
        );
        assert_eq!(pi_env(&plan), BTreeMap::new(), "{flag}");
        assert!(plan.mcp_capabilities.is_empty(), "{flag}");
        assert_eq!(plan.hidden_skills, Vec::<&str>::new(), "{flag}");
        assert_eq!(
            plan.mcp_switched_off,
            Some((flag.to_owned(), String::new()))
        );
    }
}

/// Pi cannot switch its own servers off per launch, so a list that limits them warns and RimZ's
/// entries in it still apply; a list with `*`, no list, and a grant alone do not warn. A mark on
/// one of the user's servers is unapplied, shown in explain and never warned of.
#[test]
fn pi_warns_of_a_limiting_mcps_list_and_reports_a_user_server_mark_unapplied() {
    let room = Room::new();
    let limits = "Pi cannot limit its own MCP servers per launch: the profile's mcps list applies \
                  to RimZ's capabilities only, and Pi loads every server it configures";
    for (mcps, warns) in [
        (None, false),
        (Some(&["*"][..]), false),
        (Some(&["*", "github"]), false),
        (Some(&["github"]), true),
        (Some(&["rimz-lsp"]), true),
        (Some(&[]), true),
    ] {
        let plan = room.compile(&switches(true, true), &launch("pi", mcps, &[]));
        let want: &[&str] = if warns { &[limits] } else { &[] };
        assert_eq!(mcp_warnings(&plan), want, "{mcps:?}");
    }
    let plan = room.compile(
        &switches(true, true),
        &launch("pi", Some(&["rimz-lsp", "github"]), &[]),
    );
    assert_eq!(pi_env(&plan)["RIMZ_MCP_SERVE"], "rimz-lsp");

    let mut granted = launch("pi", None, &[]);
    granted.rimz_capabilities = Some(vec!["rimz-lsp".parse().unwrap()]);
    let plan = room.compile(&switches(true, true), &granted);
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    assert_eq!(pi_env(&plan)["RIMZ_MCP_SERVE"], "rimz-lsp");

    let plan = room.compile(
        &switches(true, true),
        &launch("pi", Some(&["*", "github:always"]), &[]),
    );
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    assert_eq!(
        unapplied(&plan),
        [
            "the mcps entry `github:always` is not applied: Pi takes a load mode only for RimZ's \
          server and its capabilities"
        ]
    );
}

/// An installed extension that differs from the shipped one reads no launch variable, so a Pi
/// launch that would serve warns with the fix and serves nothing, reaching RimZ through its
/// skills. A missing extension is not stale: the launch serves as usual.
#[test]
fn a_stale_pi_extension_falls_back_to_skills_with_a_warning() {
    let room = Room::new();
    let installed = Path::new(&room.ambient["HOME"]).join(".pi/agent/extensions/rimz.ts");
    let plan = room.compile(&switches(true, true), &launch("pi", None, &[]));
    assert_eq!(pi_env(&plan).len(), 3);

    std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
    std::fs::write(&installed, "// RimZ Pi extension — _rimz_managed\nold\n").unwrap();
    let stale = format!(
        "the installed Pi extension {} differs from the one this rimz ships, so this launch \
         reaches RimZ through its skills: run `rimz hooks install pi`",
        installed.display()
    );
    let plan = room.compile(&switches(true, true), &launch("pi", None, &[]));
    assert_eq!(pi_env(&plan), BTreeMap::new());
    assert!(plan.mcp_capabilities.is_empty());
    assert_eq!(plan.mcp_stale.as_deref(), Some(stale.as_str()));
    assert!(
        plan.warnings
            .iter()
            .any(|warning| matches!(warning, LaunchPlanWarning::LaunchEnv(text) if *text == stale)),
        "{:?}",
        plan.warnings
    );
    // A launch that would serve nothing has nothing to warn of.
    let plan = room.compile(&switches(true, false), &launch("pi", None, &[]));
    assert_eq!(plan.mcp_stale, None);
    assert!(
        !plan
            .warnings
            .iter()
            .any(|warning| warning.to_string() == stale)
    );
}

/// Grok serves RimZ's MCP server through the installed `[mcp_servers.rimz]` entry reading
/// `RIMZ_MCP_SERVE` and `RIMZ_MCP_CWD`, grants `MCPTool(rimz__*)` with `allow-routine-rimz`,
/// warns on a limiting `mcps` list, reports load-mode marks unapplied, and falls back to skills
/// when an installed home predates or drifts from the shipped `[mcp_servers.rimz]` table.
#[test]
fn grok_serves_through_the_launch_env_with_grant_limit_warning_and_stale_fallback() {
    let mut room = Room::new();
    let bin = Path::new(&room.ambient["HOME"]).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    room.ambient
        .insert("PATH".into(), bin.display().to_string());
    room.ambient
        .insert("RIMZ_MCP_SERVE".into(), "rimz-notes".into());
    room.ambient.insert("RIMZ_MCP_CWD".into(), "/caller".into());
    let cwd = room.project.path().display().to_string();
    let all = "rimz-lsp,rimz-shell,rimz-watch,rimz-subagents,rimz-agents,rimz-teams,rimz-workflow,rimz-loop,rimz-message,rimz-ask,rimz-control,rimz-notes";
    let serves = |plan: &LaunchPlan, value: &str| {
        let process = plan.process();
        assert_eq!(
            process.env.get("RIMZ_MCP_SERVE").map(String::as_str),
            Some(value)
        );
        assert_eq!(process.env.get("RIMZ_MCP_CWD"), Some(&cwd));
        assert!(!process.unset.contains("RIMZ_MCP_SERVE"));
        assert!(!process.unset.contains("RIMZ_MCP_CWD"));
    };
    let serves_nothing = |plan: &LaunchPlan| {
        let process = plan.process();
        for key in ["RIMZ_MCP_SERVE", "RIMZ_MCP_CWD"] {
            assert!(!process.env.contains_key(key), "{key}: {:?}", process.env);
            assert!(process.unset.contains(key), "{key}: {:?}", process.unset);
        }
    };

    // 1. Fresh room with no installed hooks yet: serves all listed capabilities and grants
    //    `MCPTool(rimz__*)` when routine grants are on.
    let plan = room.compile(&switches(true, true), &launch("grok", None, &[]));
    serves(&plan, all);
    assert_eq!(
        plan.mcp_capabilities,
        crate::mcp::catalog::Capability::LISTED.to_vec()
    );
    assert!(
        flag_values(&plan.process().provider_argv, "--allow").contains(&"MCPTool(rimz__*)"),
        "{:?}",
        plan.process().provider_argv
    );
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());

    // Routine grants off: still serves via launch env, without the MCP allow rule.
    let plan = room.compile(&switches(false, true), &launch("grok", None, &[]));
    serves(&plan, all);
    assert!(
        !flag_values(&plan.process().provider_argv, "--allow").contains(&"MCPTool(rimz__*)"),
        "{:?}",
        plan.process().provider_argv
    );

    // Server off (`rimz-mcp-server = false`): unsets launch env variables and omits grant.
    let plan = room.compile(&switches(true, false), &launch("grok", None, &[]));
    serves_nothing(&plan);
    assert!(plan.mcp_capabilities.is_empty());
    assert!(
        !flag_values(&plan.process().provider_argv, "--allow").contains(&"MCPTool(rimz__*)"),
        "{:?}",
        plan.process().provider_argv
    );

    // 2. Limiting `mcps` list warns (Grok cannot filter its own servers), narrows `RIMZ_MCP_SERVE`,
    //    and reports load-mode marks unapplied without warning.
    let limits = "Grok cannot limit its own MCP servers per launch: the profile's mcps list \
                  applies to RimZ's capabilities only, and Grok loads every server it configures";
    let plan = room.compile(
        &switches(true, true),
        &launch("grok", Some(&["rimz-lsp", "github"]), &[]),
    );
    serves(&plan, "rimz-lsp");
    assert_eq!(mcp_warnings(&plan), [limits]);

    let plan = room.compile(
        &switches(true, true),
        &launch(
            "grok",
            Some(&["*", "rimz-lsp:always", "github:always"]),
            &[],
        ),
    );
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    let marks = unapplied(&plan);
    assert!(
        marks.iter().any(|line| line.contains("`rimz-lsp:always`"))
            && marks.iter().any(|line| line.contains("`github:always`")),
        "{marks:?}"
    );

    // 3. Installed hooks/statusline without `[mcp_servers.rimz]` (pre-MCP install) or a drifted
    //    table falls back to skills with a warning naming `rimz hooks install grok`.
    let grok_home = Path::new(&room.ambient["HOME"]).join(".grok");
    std::fs::create_dir_all(grok_home.join("hooks")).unwrap();
    std::fs::write(
        grok_home.join("config.toml"),
        "[ui.status_line]\ntype = \"command\"\ncommand = \"rimz statusline feed --source grok\"\n",
    )
    .unwrap();
    let plan = room.compile(&switches(true, true), &launch("grok", None, &[]));
    serves_nothing(&plan);
    assert!(plan.mcp_capabilities.is_empty());
    assert!(
        plan.mcp_stale
            .as_deref()
            .is_some_and(|msg| msg.contains("rimz hooks install grok")),
        "{:?}",
        plan.mcp_stale
    );
    assert!(
        !flag_values(&plan.process().provider_argv, "--allow").contains(&"MCPTool(rimz__*)"),
        "{:?}",
        plan.process().provider_argv
    );

    // Full install restores handover cleanly.
    crate::agents::find_definition("grok")
        .unwrap()
        .install_hooks(&room.ambient, Default::default())
        .unwrap();
    let plan = room.compile(&switches(true, true), &launch("grok", None, &[]));
    assert_eq!(plan.mcp_stale, None);
    serves(&plan, all);
}

/// RimZ's rendered Pi `--tools` list keeps Pi's MCP machinery: it names every MCP tool and the
/// three resource tools, so it limits only Pi's own tools, and each discovery tool Pi would turn
/// on for the served exposures (`codemode` for a `codemode` tool unless code mode is off,
/// `tool_search` for a `deferred` one). A list the user passes, and a modifiers-only list,
/// stay as written.
#[test]
fn pi_rendered_tools_keep_mcp_tools_and_name_the_discovery_tools() {
    let room = Room::new();
    let argv = |server: bool,
                rendered: bool,
                args: &[&str],
                mcps: Option<&[&str]>,
                code_mode: Option<bool>| {
        let mut request = launch("pi", mcps, args);
        request.tools = rendered.then(|| vec!["Bash".to_owned()]);
        request.identity.params.code_mode = code_mode;
        let argv = room
            .compile(&switches(true, server), &request)
            .process()
            .provider_argv
            .clone();
        flag_values(&argv, "--tools")
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mcp = "mcp__*,list_mcp_resources,list_mcp_resource_templates,read_mcp_resource";
    let bash = &["--tools", "bash"][..];
    for (server, rendered, args, mcps, code_mode, want) in [
        (true, true, bash, None, None, format!("bash,{mcp},codemode")),
        (
            true,
            true,
            &["--tools", "bash,codemode"][..],
            None,
            Some(true),
            format!("bash,codemode,{mcp}"),
        ),
        (
            true,
            true,
            bash,
            None,
            Some(false),
            format!("bash,{mcp},tool_search"),
        ),
        (
            true,
            true,
            bash,
            Some(&["rimz-notes:deferred"][..]),
            None,
            format!("bash,{mcp},tool_search"),
        ),
        (
            true,
            true,
            bash,
            Some(&["rimz-notes:always"][..]),
            Some(false),
            format!("bash,{mcp}"),
        ),
        (
            true,
            true,
            bash,
            Some(&["rimz-notes:always", "rimz-lsp"][..]),
            None,
            format!("bash,{mcp},codemode"),
        ),
        (false, true, bash, None, None, format!("bash,{mcp}")),
        (true, false, bash, None, None, "bash".to_owned()),
        (
            true,
            false,
            &["--tools", "+codemode"][..],
            None,
            Some(true),
            "+codemode".to_owned(),
        ),
    ] {
        assert_eq!(
            argv(server, rendered, args, mcps, code_mode),
            [want],
            "server {server}, rendered {rendered}, args {args:?}, mcps {mcps:?}, code mode \
             {code_mode:?}"
        );
    }
    assert_eq!(
        argv(
            true,
            true,
            &["--tools", "bash", "--tools", "read"],
            None,
            None
        ),
        [format!("bash,{mcp},codemode"), "read".to_owned()]
    );

    // A list that maps to no Pi tool limits Pi's own tools to none and keeps MCP, which
    // `--no-tools` would switch off, so a launch granted only RimZ's tools still reaches them.
    // `--no-mcp` connects no server, so there is no MCP to keep.
    let no_tools = |args: &[&str], code_mode: Option<bool>, granted: bool| {
        let mut request = launch("pi", None, args);
        request.tools = Some(Vec::new());
        request.identity.params.code_mode = code_mode;
        if granted {
            request.rimz_capabilities = Some(vec!["rimz-lsp".parse().unwrap()]);
        }
        let plan = room.compile(&switches(true, true), &request);
        let process = plan.process();
        (
            process.provider_argv.clone(),
            process.env.get("RIMZ_MCP_SERVE").cloned(),
        )
    };
    for (args, code_mode, granted, want) in [
        (&["--no-tools"][..], None, false, format!("{mcp},codemode")),
        (
            &["--no-tools", "--no-skills"],
            None,
            true,
            format!("{mcp},codemode"),
        ),
        (
            &["--no-tools", "--exclude-tools", "codemode"],
            Some(false),
            true,
            format!("{mcp},tool_search"),
        ),
    ] {
        let (argv, serve) = no_tools(args, code_mode, granted);
        assert!(!argv.iter().any(|arg| arg == "--no-tools"), "{argv:?}");
        assert_eq!(flag_values(&argv, "--tools"), [want.as_str()], "{argv:?}");
        if granted {
            assert_eq!(serve.as_deref(), Some("rimz-lsp"), "{argv:?}");
        }
    }
    // RimZ's rendered flag comes first; a later `--tools` is the user's own and stays as written.
    let (argv, _) = no_tools(&["--no-tools", "--tools", "+grep"], None, false);
    assert_eq!(
        flag_values(&argv, "--tools"),
        [format!("{mcp},codemode").as_str(), "+grep"],
        "{argv:?}"
    );
    assert!(!argv.iter().any(|arg| arg == "--no-tools"), "{argv:?}");
    let (argv, serve) = no_tools(&["--no-tools", "--no-mcp"], None, false);
    assert!(argv.iter().any(|arg| arg == "--no-tools"), "{argv:?}");
    assert!(argv.iter().any(|arg| arg == "--no-mcp"), "{argv:?}");
    assert_eq!(
        flag_values(&argv, "--tools"),
        Vec::<&str>::new(),
        "{argv:?}"
    );
    assert_eq!(serve, None);
}

/// The marks the launch cannot apply, as `rimz agents explain --mcps` reports them.
fn unapplied(plan: &LaunchPlan) -> Vec<String> {
    plan.process()
        .unapplied_marks
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// The machine config with the server switches and two teams a launch may sit on: `staged`, with
/// a pipeline, and `unstaged`, without one.
fn teams(routine: bool, tools: bool) -> crate::config::MachineConfig {
    let mut machine: crate::config::MachineConfig =
        toml::from_str(&switches(routine, tools)).unwrap();
    machine.agents.teams =
        toml::from_str("[staged]\nstages = ['Plan']\n[unstaged]\nkeep-warm = 'off'\n").unwrap();
    machine
}

/// `request` as its recorded launch places it on `team`, in its role `lead`.
fn on_team(mut request: ExecRequest, team: Option<&str>) -> ExecRequest {
    request.identity.params.team = team.map(str::to_owned);
    request.identity.params.role = team.map(|_| "lead".to_owned());
    request
}

/// A launch of `kind` carrying the built-in consensus layer, on `team`.
fn layered(kind: &str, mcps: Option<&[&str]>, team: Option<&str>) -> ExecRequest {
    let mut request = on_team(launch(kind, mcps, &[]), team);
    request.system_prompt_file = Some(crate::config::PromptSource::Text {
        origin: PathBuf::from("/defs/seat.md"),
        text: "Base.\n".to_owned(),
    });
    request.team_prompt = Some(crate::harness::team_prompt::TeamPrompt {
        consensus: crate::harness::team_prompt::Consensus::BuiltIn,
        files: vec![crate::config::PromptSource::Text {
            origin: PathBuf::from("/defs/pipeline.md"),
            text: "Pipeline.\n".to_owned(),
        }],
    });
    request
}

/// A launch of `kind` in a role seat of the staged team, as a fresh seat launch carries it.
fn seat(kind: &str, mcps: Option<&[&str]>) -> ExecRequest {
    layered(kind, mcps, Some("staged"))
}

/// A role seat of a staged team is served the board tools and loads them up front, whatever its
/// lists say: a list that leaves them out, a blanket `rimz:deferred`, an empty list, an old
/// recorded `rimz-blackboard:deferred` entry, and a seat with no team prompt layer, as a recorded
/// single resume carries it. Every other launch is served neither tool, a team prompt layer
/// notwithstanding: a solo launch, a roleless cell of the staged team's layout, a seat of an
/// unstaged team or of a team that no longer resolves, a child, and an old recorded `mcps` entry or
/// grant naming `rimz-blackboard`. No kind warns.
#[test]
fn a_staged_seat_loads_the_board_tools_up_front_and_no_other_launch_is_served_them() {
    use crate::mcp::catalog::Capability;
    let room = Room::new();
    let on = teams(true, true);
    let no_warnings = Vec::<String>::new();
    let claude = |request: &ExecRequest| {
        let plan = room.compile_config(&on, request, Isolation::Host);
        assert_eq!(mcp_warnings(&plan), no_warnings, "{:?}", request.mcps);
        let entry = claude_entry(&plan.process().provider_argv).map(|(entry, _)| {
            (
                entry.get("alwaysLoad").and_then(serde_json::Value::as_bool),
                entry["args"].clone(),
            )
        });
        (
            entry,
            plan.mcp_capabilities.contains(&Capability::Blackboard),
        )
    };
    let only = |names: &[&str]| -> Vec<String> {
        crate::mcp::catalog::serve_args(
            &names
                .iter()
                .map(|name| Capability::from_name(name).unwrap())
                .collect::<Vec<_>>(),
        )
    };
    let board = ["--always", "rimz-blackboard"].map(str::to_owned);
    let up_front = |args: Vec<String>| serde_json::json!([args, board.to_vec()].concat());
    let listed: Vec<&str> = Capability::LISTED.map(Capability::name).into();
    let with_board: Vec<&str> = listed.iter().copied().chain(["rimz-blackboard"]).collect();
    for (request, always_load, args) in [
        (seat("claude", None), None, up_front(only(&with_board))),
        (
            seat("claude", Some(&["rimz:deferred"])),
            None,
            up_front(only(&with_board)),
        ),
        (
            seat(
                "claude",
                Some(&["rimz:deferred", "rimz-blackboard:deferred"]),
            ),
            None,
            up_front(only(&with_board)),
        ),
        (
            seat("claude", Some(&["rimz-lsp"])),
            None,
            up_front(only(&["rimz-lsp", "rimz-blackboard"])),
        ),
        (
            seat("claude", Some(&[])),
            None,
            up_front(only(&["rimz-blackboard"])),
        ),
        (
            on_team(launch("claude", None, &[]), Some("staged")),
            None,
            up_front(only(&with_board)),
        ),
    ] {
        assert_eq!(
            claude(&request),
            (Some((always_load, args)), true),
            "{:?}",
            request.mcps
        );
    }
    let mut child = on_team(launch("claude", None, &[]), Some("staged"));
    child.subagent = true;
    let roleless = |mcps: Option<&[&str]>| {
        let mut cell = seat("claude", mcps);
        cell.identity.params.role = None;
        cell
    };
    let mut granted = launch("claude", None, &[]);
    granted.rimz_capabilities = Some(vec![
        "rimz-lsp".parse().unwrap(),
        "rimz-blackboard".parse().unwrap(),
    ]);
    for (request, entry) in [
        (
            launch("claude", Some(&["rimz:deferred"]), &[]),
            Some((Some(false), serde_json::json!(only(&listed)))),
        ),
        (
            layered("claude", None, None),
            Some((None, serde_json::json!(only(&listed)))),
        ),
        (
            roleless(None),
            Some((None, serde_json::json!(only(&listed)))),
        ),
        (roleless(Some(&[])), None),
        (
            layered("claude", None, Some("unstaged")),
            Some((None, serde_json::json!(only(&listed)))),
        ),
        (
            layered("claude", None, Some("gone")),
            Some((None, serde_json::json!(only(&listed)))),
        ),
        (
            child,
            Some((
                None,
                serde_json::json!(only(&[
                    "rimz-lsp",
                    "rimz-shell",
                    "rimz-watch",
                    "rimz-workflow",
                    "rimz-message",
                    "rimz-control",
                    "rimz-notes"
                ])),
            )),
        ),
        (launch("claude", Some(&["rimz-blackboard"]), &[]), None),
        (
            granted,
            Some((None, serde_json::json!(only(&["rimz-lsp"])))),
        ),
    ] {
        assert_eq!(
            claude(&request),
            (entry, false),
            "{:?} {:?}",
            request.mcps,
            request.identity.params.team
        );
    }
    let served = |request: &ExecRequest| {
        let plan = room.compile_config(&on, request, Isolation::Host);
        assert_eq!(mcp_warnings(&plan), no_warnings);
        plan.process().env.get("RIMZ_MCP_SERVE").cloned()
    };
    let deferred = "rimz-lsp:deferred,rimz-shell:deferred,rimz-watch:deferred,\
                    rimz-subagents:deferred,rimz-agents:deferred,rimz-teams:deferred,\
                    rimz-workflow:deferred,rimz-loop:deferred,rimz-message:deferred,\
                    rimz-ask:deferred,rimz-control:deferred,rimz-notes:deferred";
    assert_eq!(
        served(&seat("antigravity", Some(&["rimz:deferred"]))),
        Some(format!("{deferred},rimz-blackboard:always"))
    );
    assert_eq!(
        served(&seat("antigravity", Some(&["rimz-blackboard:deferred"]))),
        Some("rimz-blackboard:always".to_owned())
    );
    assert_eq!(
        served(&seat("antigravity", Some(&["rimz-lsp"]))),
        Some("rimz-lsp,rimz-blackboard:always".to_owned())
    );
    assert_eq!(
        served(&layered("antigravity", Some(&["rimz:deferred"]), None)),
        Some(deferred.to_owned())
    );
    let opencode_loads = |request: &ExecRequest| {
        let plan = room.compile_config(&on, request, Isolation::Host);
        assert_eq!(mcp_warnings(&plan), no_warnings);
        plan.process()
            .env
            .get("RIMZ_LAUNCH_MCP_TOOLS")
            .map(|raw| serde_json::from_str::<serde_json::Value>(raw).unwrap())
    };
    let native_board =
        Some(serde_json::json!({"blackboard_flip": "native", "blackboard_record": "native"}));
    for mcps in [
        None,
        Some(&["rimz:deferred"][..]),
        Some(&["rimz-blackboard:deferred"]),
        Some(&["rimz-lsp"]),
    ] {
        assert_eq!(
            opencode_loads(&seat("opencode", mcps)),
            native_board,
            "{mcps:?}"
        );
    }
    assert_eq!(opencode_loads(&layered("opencode", None, None)), None);
    let mut opencode_code_mode = seat("opencode", None);
    opencode_code_mode.identity.params.code_mode = Some(true);
    assert_eq!(
        opencode_loads(&opencode_code_mode),
        Some(serde_json::json!({"blackboard_flip": "pinned", "blackboard_record": "pinned"}))
    );
    let pi_exposure = |request: &ExecRequest| {
        let plan = room.compile_config(&on, request, Isolation::Host);
        assert_eq!(mcp_warnings(&plan), no_warnings);
        plan.process()
            .env
            .get("RIMZ_PI_MCP_EXPOSURE")
            .map(|raw| serde_json::from_str::<serde_json::Value>(raw).unwrap())
    };
    assert_eq!(
        pi_exposure(&seat("pi", None)),
        Some(serde_json::json!({
            "toolExposure": {"blackboard_flip": "direct", "blackboard_record": "direct"}
        }))
    );
    assert_eq!(
        pi_exposure(&seat("pi", Some(&["*", "rimz:deferred"]))),
        Some(serde_json::json!({
            "exposure": "deferred",
            "toolExposure": {"blackboard_flip": "direct", "blackboard_record": "direct"}
        }))
    );
    assert_eq!(
        pi_exposure(&seat("pi", Some(&["*", "rimz-blackboard:deferred"]))),
        Some(serde_json::json!({
            "toolExposure": {"blackboard_flip": "direct", "blackboard_record": "direct"}
        }))
    );
    assert_eq!(
        pi_exposure(&layered("pi", None, Some("unstaged"))),
        Some(serde_json::json!({}))
    );
    served(&seat("codex", None));
    served(&seat("codex", Some(&["rimz:deferred"])));
    served(&seat("qwen", None));
}

/// The Board writes fragment follows the consensus directly, built in or a file, and names the
/// blackboard tools exactly when the launch serves them: on a role seat of a staged team whose
/// launch serves RimZ's server, whatever its lists say, and on no other launch.
#[test]
fn the_board_writes_fragment_follows_the_consensus_by_what_the_launch_serves() {
    use crate::harness::team_prompt::{BUILT_IN_CONSENSUS, BoardWrites};
    let room = Room::new();
    let composed = |machine: &crate::config::MachineConfig, request: &ExecRequest| {
        room.compile_config(machine, request, Isolation::Host)
            .prompt
            .composed
            .unwrap()
    };
    let after = |consensus: &str, fragment: BoardWrites| {
        format!(
            "{}\n\n{}\n\nPipeline.\n",
            consensus.trim_end(),
            fragment.text().trim_end()
        )
    };
    // The launch rewrites the consensus's `rimz(x)` by reach; its last paragraph names none.
    let built_in = BUILT_IN_CONSENSUS.trim_end().rsplit("\n\n").next().unwrap();
    let on = teams(true, true);
    // A non-fresh Antigravity launch serves its tools through the launch env, so it gets the
    // tools fragment too.
    let mut resumed = seat("antigravity", None);
    resumed.action = ExecAction::Resume {
        session_id: "conversation".to_owned(),
        extra_args: Vec::new(),
    };
    let mut roleless = seat("claude", None);
    roleless.identity.params.role = None;
    for (machine, request, fragment) in [
        (&on, seat("claude", None), BoardWrites::Tools),
        (&on, seat("codex", Some(&["rimz-lsp"])), BoardWrites::Tools),
        (&on, seat("antigravity", None), BoardWrites::Tools),
        (&on, resumed, BoardWrites::Tools),
        (&on, seat("opencode", None), BoardWrites::Tools),
        (&on, seat("pi", None), BoardWrites::Tools),
        (&on, seat("claude", Some(&["rimz-lsp"])), BoardWrites::Tools),
        (&on, seat("claude", Some(&[])), BoardWrites::Tools),
        (
            &teams(true, false),
            seat("claude", None),
            BoardWrites::Shell,
        ),
        (&on, seat("qwen", None), BoardWrites::Shell),
        (&on, roleless, BoardWrites::Shell),
        (
            &on,
            layered("claude", None, Some("unstaged")),
            BoardWrites::Shell,
        ),
        (
            &on,
            layered("claude", None, Some("gone")),
            BoardWrites::Shell,
        ),
        (&on, layered("claude", None, None), BoardWrites::Shell),
    ] {
        let text = composed(machine, &request);
        let label = format!(
            "{} {:?} {:?} {:?}",
            request.kind, request.mcps, request.action, request.identity.params.team
        );
        assert!(text.starts_with("Base.\n\n# Team consensus\n"), "{label}");
        assert!(text.ends_with(&after(built_in, fragment)), "{label}");
        assert_eq!(text.matches("## Board writes").count(), 1, "{label}");
    }
    let file = room.project.path().join("consensus.md");
    std::fs::write(&file, "Our consensus.\n").unwrap();
    let mut own = seat("claude", None);
    if let Some(layer) = own.team_prompt.as_mut() {
        layer.consensus = crate::harness::team_prompt::Consensus::File(file);
    }
    assert_eq!(
        composed(&on, &own),
        format!("Base.\n\n{}", after("Our consensus.", BoardWrites::Tools))
    );
    let mut alone = seat("claude", None);
    alone.team_prompt = None;
    assert_eq!(composed(&on, &alone), "Base.\n");
}

/// The plan's MCP warnings, whichever key they name: the launch's own MCP warnings (carried as
/// `LaunchEnv`), the wording warnings, and a kind's refusal of an `mcps` list.
fn mcp_warnings(plan: &LaunchPlan) -> Vec<String> {
    let own = &plan.process().mcp_warnings;
    plan.warnings
        .iter()
        .filter(|warning| match warning {
            LaunchPlanWarning::LaunchEnv(text) => own.contains(text),
            LaunchPlanWarning::McpWording(_) | LaunchPlanWarning::McpsUnsupported { .. } => true,
            _ => false,
        })
        .map(ToString::to_string)
        .collect()
}

/// `*` limits nothing, alone or beside marks: every capability a list may name, no allowlist or
/// switch-off, and the `lsp` tool as when absent.
#[test]
fn a_star_list_limits_nothing_on_claude_or_codex() {
    let room = Room::new();
    room.codex_config("config.toml", "[mcp_servers.github]\ncommand = 'gh'\n");
    for mcps in [
        &["*"][..],
        &["*", "rimz:always"],
        &["rimz-lsp:deferred", "*", "github:always"],
    ] {
        let request = launch("claude", Some(mcps), &["--tools", "Bash"]);
        let argv = room
            .compile(&switches(true, true), &request)
            .process()
            .provider_argv
            .clone();
        let (entry, _) = claude_entry(&argv).unwrap();
        let args: Vec<_> = entry["args"].as_array().unwrap().iter().collect();
        assert_eq!(
            args.iter().filter(|arg| **arg == "--only").count(),
            crate::mcp::catalog::Capability::LISTED.len(),
            "{argv:?}"
        );
        assert_eq!(allowlist(&claude_settings(&argv)), None, "{mcps:?}");
        let reminders = crate::harness::launch_reminders::LaunchReminders {
            mcp_server: Some((PathBuf::from("/bin/rimz"), Vec::new())),
            ..Default::default()
        };
        assert!(
            reminders
                .mcp_capabilities(&request)
                .contains(&crate::mcp::catalog::Capability::Lsp),
            "{mcps:?}"
        );

        let argv = room
            .compile(&switches(true, true), &launch("codex", Some(mcps), &[]))
            .process()
            .provider_argv
            .clone();
        assert_eq!(codex_disabled(&argv), Vec::<String>::new(), "{mcps:?}");
        let args = codex_entry(&argv).unwrap()["args"].clone();
        let only = args
            .as_array()
            .unwrap()
            .iter()
            .filter(|arg| arg.as_str() == Some("--only"))
            .count();
        assert_eq!(
            only,
            crate::mcp::catalog::Capability::LISTED.len(),
            "{args}"
        );
    }
}

/// Claude: a mark on `rimz` sets the server's `alwaysLoad` unless a
/// capability's own `always` would be overridden by it; a capability's own
/// mark becomes a `serve` flag.
#[test]
fn claude_marks_become_always_load_and_serve_flags() {
    let room = Room::new();
    let compile = |mcps: &[&str]| {
        let plan = room.compile(&switches(true, true), &launch("claude", Some(mcps), &[]));
        let (entry, _) = claude_entry(&plan.process().provider_argv).unwrap();
        (entry, mcp_warnings(&plan))
    };
    // A blanket entry serves every group a list may name, as `--only` arguments.
    let listed = crate::mcp::catalog::serve_args(&crate::mcp::catalog::Capability::LISTED);
    let after = |served: &[String], flags: &[&str]| {
        let mut args = served.to_vec();
        args.extend(flags.iter().map(|flag| (*flag).to_owned()));
        args
    };
    for (mcps, always_load, args) in [
        (&["rimz:always"][..], Some(true), listed.clone()),
        (&["rimz:deferred"], Some(false), listed.clone()),
        (
            &["rimz:deferred", "rimz-lsp:always"],
            None,
            after(&listed, &["--always", "rimz-lsp"]),
        ),
        (
            &["rimz:always", "rimz-lsp:deferred"],
            Some(true),
            after(&listed, &["--deferred", "rimz-lsp"]),
        ),
        (
            &["*", "rimz-watch:deferred", "rimz-notes:always"],
            None,
            after(
                &listed,
                &["--deferred", "rimz-watch", "--always", "rimz-notes"],
            ),
        ),
        (
            &["rimz-lsp:always", "rimz-watch"],
            None,
            after(
                &["mcp", "serve", "--only", "rimz-lsp", "--only", "rimz-watch"].map(str::to_owned),
                &["--always", "rimz-lsp"],
            ),
        ),
    ] {
        let (entry, warnings) = compile(mcps);
        assert_eq!(
            entry.get("alwaysLoad").and_then(serde_json::Value::as_bool),
            always_load,
            "{mcps:?}"
        );
        assert_eq!(entry["args"], serde_json::json!(args), "{mcps:?}");
        assert_eq!(warnings, Vec::<String>::new(), "{mcps:?}");
    }
}

/// A mark a launch cannot apply reaches explain once, naming its entry, never the launch
/// warnings, and the launch still compiles without it. Claude's code mode offers the model only
/// REPL and Poll, so no mark of RimZ's applies there, nor a staged seat's up-front board load.
#[test]
fn claude_marks_it_cannot_apply_reach_explain_and_never_warn() {
    let room = Room::new();
    let plan = room.compile(
        &switches(true, true),
        &launch(
            "claude",
            Some(&["*", "github:always", "linear:deferred"]),
            &[],
        ),
    );
    let (entry, _) = claude_entry(&plan.process().provider_argv).unwrap();
    assert_eq!(entry.get("alwaysLoad"), None);
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    assert_eq!(
        unapplied(&plan),
        [
            "the mcps entry `github:always` is not applied: Claude takes a load mode only for RimZ's server and its capabilities",
            "the mcps entry `linear:deferred` is not applied: Claude takes a load mode only for RimZ's server and its capabilities",
        ]
    );
    let plan = room.compile(
        &switches(true, false),
        &launch(
            "claude",
            Some(&["rimz:always", "rimz-lsp:deferred", "github"]),
            &[],
        ),
    );
    assert_eq!(claude_entry(&plan.process().provider_argv), None);
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    assert_eq!(
        unapplied(&plan),
        [
            "the mcps entry `rimz:always` is not applied: RimZ's MCP server is off for this launch",
            "the mcps entry `rimz-lsp:deferred` is not applied: RimZ's MCP server is off for this launch",
        ]
    );

    let mut coded = launch(
        "claude",
        Some(&["rimz:always", "rimz-lsp:deferred", "github:always"]),
        &[],
    );
    coded.identity.params.code_mode = Some(true);
    let plan = room.compile(&switches(true, true), &coded);
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    assert_eq!(
        unapplied(&plan),
        [
            "the mcps entry `rimz:always` is not applied: Claude's code mode offers the model only REPL and Poll, so no MCP tool loads up front",
            "the mcps entry `rimz-lsp:deferred` is not applied: Claude's code mode offers the model only REPL and Poll, so no MCP tool loads up front",
            "the mcps entry `github:always` is not applied: Claude takes a load mode only for RimZ's server and its capabilities",
        ]
    );
    let mut seated = seat("claude", Some(&["rimz-lsp:always"]));
    seated.identity.params.code_mode = Some(true);
    let plan = room.compile_config(&teams(true, true), &seated, Isolation::Host);
    assert_eq!(
        unapplied(&plan),
        [
            "the mcps entry `rimz-lsp:always` is not applied: Claude's code mode offers the model only REPL and Poll, so no MCP tool loads up front",
            "the `always` load a staged team's role seat gives `rimz-blackboard` is not applied: Claude's code mode offers the model only REPL and Poll, so no MCP tool loads up front",
        ]
    );

    crate::store::call::create(
        &room.state,
        &crate::store::call::CallRecord {
            launch_id: "launch-coded-schema".into(),
            seats: Vec::new(),
            stay: false,
            rest_secs: None,
            rest_booked_at: None,
            answer_type: Some("{ verdict: any }".to_owned()),
            created_at: jiff::Timestamp::now(),
            deadline: None,
            answer: None,
            asked: None,
            timed_out_at: None,
        },
    )
    .unwrap();
    let mut coded_schema = launch("claude", Some(&[]), &[]);
    coded_schema.identity.launch_id = Some("launch-coded-schema".into());
    coded_schema.identity.params.code_mode = Some(true);
    let plan = room.compile(&switches(true, true), &coded_schema);
    assert_eq!(
        unapplied(&plan),
        [
            "the `always` load a launch with an answer schema gives `rimz-submit` is not applied: Claude's code mode offers the model only REPL and Poll, so no MCP tool loads up front",
        ]
    );
}

/// The `omit_tools_from` override for `server`, when the argv carries one.
fn codex_omit(argv: &[String], server: &str) -> Option<toml::Value> {
    codex_overrides(argv).into_iter().find_map(|table| {
        table
            .get("mcp_servers")?
            .get(server)?
            .get("omit_tools_from")
            .cloned()
    })
}

/// Codex: always omits a server's tools from deferral, deferred restores
/// Codex's default; a user server takes a mark only when the account's config
/// defines it under a name a `-c` key can address.
#[test]
fn codex_marks_set_omit_tools_from_per_server() {
    let room = Room::new();
    room.codex_config(
        "config.toml",
        "[mcp_servers.github]\ncommand = 'gh'\n[mcp_servers.\"my.server\"]\ncommand = 'x'\n\
         [mcp_servers.\"team=lab\"]\ncommand = 't'\n",
    );
    room.codex_config("work.config.toml", "[mcp_servers.chosen]\ncommand = 'c'\n");
    let deferred = toml::Value::Array(Vec::new());
    let always = toml::Value::try_from(["deferred"]).unwrap();
    let compile = |mcps: &[&str], args: &[&str]| {
        let plan = room.compile(&switches(true, true), &launch("codex", Some(mcps), args));
        assert_eq!(mcp_warnings(&plan), Vec::<String>::new(), "{mcps:?}");
        (plan.process().provider_argv.clone(), unapplied(&plan))
    };
    let (argv, warnings) = compile(&["*", "rimz:always", "github:deferred"], &[]);
    assert_eq!(codex_omit(&argv, "rimz"), Some(always.clone()));
    assert_eq!(codex_omit(&argv, "github"), Some(deferred.clone()));
    assert_eq!(warnings, Vec::<String>::new());
    let (argv, _) = compile(&["rimz:deferred", "chosen:always"], &["--profile", "work"]);
    assert_eq!(codex_omit(&argv, "rimz"), Some(deferred));
    assert_eq!(codex_omit(&argv, "chosen"), Some(always));
    let (argv, _) = compile(&["*"], &[]);
    assert_eq!(codex_omit(&argv, "rimz"), None);

    let (argv, warnings) = compile(
        &[
            "*",
            "rimz-lsp:always",
            "absent:always",
            "my.server:deferred",
            "team=lab:always",
        ],
        &[],
    );
    assert_eq!(codex_omit(&argv, "rimz"), None);
    assert!(
        !argv.iter().any(|arg| arg.starts_with("mcp_servers.team")),
        "{argv:?}"
    );
    assert_eq!(
        warnings,
        [
            "the mcps entry `rimz-lsp:always` is not applied: Codex takes a load mode per server, so rimz-lsp loads as the rimz server does",
            "the mcps entry `absent:always` is not applied: the account's Codex config defines no MCP server `absent`",
            "the mcps entry `my.server:deferred` is not applied: a Codex -c override cannot name a server whose name holds a `.` or `=`",
            "the mcps entry `team=lab:always` is not applied: a Codex -c override cannot name a server whose name holds a `.` or `=`",
        ]
    );
}

#[test]
fn a_kind_without_mcp_servers_takes_a_bare_star_silently() {
    let room = Room::new();
    for (mcps, warns) in [
        (&["*"][..], false),
        (&["*", "*"], false),
        (&["*", "github"], true),
    ] {
        let plan = room.compile(&switches(true, true), &launch("amp", Some(mcps), &[]));
        assert_eq!(mcp_warnings(&plan).len(), usize::from(warns), "{mcps:?}");
    }
}

/// A launch that registers a capability's tools hides the rimz skill of the
/// same name from the model, on Claude and Codex, with a profile list and
/// without one; a launch that registers nothing hides nothing.
/// Antigravity and Pi hide the skills of the capabilities they serve only in the scoped view,
/// on a launch with no agent file and on a resume too: on the host neither has a per-launch
/// skill switch, so the launch hides none and reports none hidden.
#[test]
fn antigravity_and_pi_hide_the_skills_of_the_capabilities_they_serve_only_when_scoped() {
    let room = Room::new();
    let hidden = |request: &ExecRequest, tools: bool, isolation| {
        room.compile_at(&switches(true, tools), request, isolation)
            .hidden_skills
    };
    for kind in ["antigravity", "pi"] {
        let mut request = launch(kind, Some(&["rimz-lsp", "rimz-watch"]), &[]);
        assert_eq!(
            hidden(&request, true, Isolation::Scoped),
            ["rimz-lsp", "rimz-watch"],
            "{kind}"
        );
        assert_eq!(
            hidden(&request, true, Isolation::Host),
            Vec::<&str>::new(),
            "{kind}"
        );
        request.action = ExecAction::Resume {
            session_id: "conversation".to_owned(),
            extra_args: Vec::new(),
        };
        assert_eq!(
            hidden(&request, true, Isolation::Scoped),
            ["rimz-lsp", "rimz-watch"],
            "{kind}"
        );
        assert_eq!(
            hidden(&request, true, Isolation::Host),
            Vec::<&str>::new(),
            "{kind}"
        );
        assert_eq!(
            hidden(&request, false, Isolation::Scoped),
            Vec::<&str>::new(),
            "{kind}"
        );
    }
}

#[test]
fn a_child_is_served_no_capability_that_launches() {
    use crate::mcp::catalog::Capability;

    let room = Room::new();
    let served = |request: &ExecRequest| {
        room.compile(&switches(true, true), request)
            .mcp_capabilities
    };
    for kind in ["claude", "pi"] {
        let peer = served(&launch(kind, None, &[]));
        for capability in [Capability::Subagents, Capability::Agents, Capability::Teams] {
            assert!(peer.contains(&capability), "{kind}: {peer:?}");
        }
        let mut child = launch(kind, None, &[]);
        child.subagent = true;
        assert_eq!(
            served(&child),
            [
                Capability::Lsp,
                Capability::Shell,
                Capability::Watch,
                Capability::Workflow,
                Capability::Message,
                Capability::Control,
                Capability::Notes
            ],
            "{kind}"
        );
    }
}

#[test]
fn a_registered_capability_hides_its_skill_from_the_host_view() {
    let room = Room::new();
    let home = Path::new(&room.ambient["HOME"]);
    let names = [
        "commit",
        "rimz-agents",
        "rimz-control",
        "rimz-lsp",
        "rimz-notes",
        "rimz-subagents",
        "rimz-teams",
        "rimz-watch",
    ];
    for root in [home.join(".claude/skills"), home.join(".agents/skills")] {
        for name in names {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(
                root.join(name).join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {name}\n---\n{name}\n"),
            )
            .unwrap();
        }
    }
    let all = [
        "rimz-agents",
        "rimz-control",
        "rimz-lsp",
        "rimz-notes",
        "rimz-subagents",
        "rimz-teams",
        "rimz-watch",
    ];
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for kind in ["claude", "codex"] {
        for listed in [false, true] {
            for (server, mcps, hidden) in [
                (true, None, &all[..]),
                (
                    true,
                    Some(&["rimz-watch", "rimz-lsp", "github"][..]),
                    &["rimz-lsp", "rimz-watch"][..],
                ),
                (true, Some(&[][..]), &[][..]),
                (false, None, &[][..]),
            ] {
                let mut request = launch(kind, mcps, &[]);
                request.skills = listed.then(|| names.map(|name| name.parse().unwrap()).to_vec());
                let plan = room.compile(&switches(true, server), &request);
                let unlisted = match &plan.process().host_skills {
                    Some(crate::agents::skills::HostSkillPlan::Applied { unlisted, .. }) => {
                        serde_json::to_value(unlisted).unwrap()
                    }
                    _ => serde_json::json!([]),
                };
                actual.push((
                    format!("{kind} listed={listed} {mcps:?} server={server}"),
                    unlisted,
                ));
                expected.push((
                    format!("{kind} listed={listed} {mcps:?} server={server}"),
                    serde_json::json!(hidden),
                ));
            }
        }
    }
    for listed in [false, true] {
        for off in [
            ["-c", "mcp_servers.rimz.enabled=false"],
            ["--config", "mcp_servers={rimz={enabled=false}}"],
        ] {
            let mut request = launch("codex", None, &off);
            request.skills = listed.then(|| names.map(|name| name.parse().unwrap()).to_vec());
            let plan = room.compile(&switches(true, true), &request);
            let unlisted = match &plan.process().host_skills {
                Some(crate::agents::skills::HostSkillPlan::Applied { unlisted, .. }) => {
                    serde_json::to_value(unlisted).unwrap()
                }
                _ => serde_json::json!([]),
            };
            actual.push((format!("codex listed={listed} {off:?}"), unlisted));
            expected.push((
                format!("codex listed={listed} {off:?}"),
                serde_json::json!([]),
            ));
        }
    }
    assert_eq!(actual, expected);
}

/// A launch that gets no subagent surface (a profile with `subagents = []`, a child)
/// is handed a server without `rimz-subagents`, and its plan, launch env, and withheld skills
/// agree with what the server serves.
#[test]
fn a_launch_allowed_no_subagents_is_served_no_subagent_tool_and_withheld_its_skill() {
    use crate::mcp::catalog::Capability;
    let room = Room::new();
    let home = Path::new(&room.ambient["HOME"]);
    let names = ["rimz-lsp", "rimz-subagents"];
    for name in names {
        let root = home.join(".claude/skills").join(name);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name}\n---\n{name}\n"),
        )
        .unwrap();
    }
    let mut machine: crate::config::MachineConfig = toml::from_str(&switches(true, true)).unwrap();
    machine.agents.profiles = toml::from_str(
        "[mute]\nagent = 'claude'\nsubagents = []\n[agy-mute]\nagent = 'antigravity'\nsubagents = []\n",
    )
    .unwrap();
    // `subagents = []` limits a launch's children only, so it keeps the agent and team tools;
    // a child loses every capability that launches agents, `rimz-loop` too, and `rimz-ask`,
    // since its question goes in its result for its launcher.
    let served = |withheld: &[Capability]| -> Vec<Capability> {
        Capability::LISTED
            .into_iter()
            .filter(|capability| !withheld.contains(capability))
            .collect()
    };
    let child_denied = [
        Capability::Subagents,
        Capability::Agents,
        Capability::Teams,
        Capability::Loop,
        Capability::Ask,
    ];
    let mute = |kind: &str, profile: &str| {
        let mut request = launch(kind, None, &[]);
        request.identity.params.profile = Some(profile.to_owned());
        request
    };
    let mut child = launch("claude", None, &[]);
    child.subagent = true;
    for (case, mut request, served) in [
        (
            "profile",
            mute("claude", "mute"),
            served(&[Capability::Subagents]),
        ),
        ("child", child, served(&child_denied)),
    ] {
        let only: Vec<_> = served
            .iter()
            .flat_map(|capability| ["--only", capability.name()])
            .collect();
        let plan = room.compile_config(&machine, &request, Isolation::Host);
        let (entry, _) = claude_entry(&plan.process().provider_argv).unwrap();
        let mut args = vec!["mcp", "serve"];
        args.extend(&only);
        assert_eq!(entry["args"], serde_json::json!(args), "{case}");
        assert_eq!(plan.mcp_capabilities, served, "{case}");

        request.skills = Some(names.map(|name| name.parse().unwrap()).to_vec());
        for isolation in [Isolation::Host, Isolation::Scoped] {
            let plan = room.compile_config(&machine, &request, isolation);
            assert!(
                plan.withheld_skills.contains(&"rimz-subagents"),
                "{case} {isolation:?}: {:?}",
                plan.withheld_skills
            );
            assert!(!plan.hidden_skills.contains(&"rimz-subagents"), "{case}");
        }
        let plan = room.compile_config(&machine, &request, Isolation::Host);
        let Some(crate::agents::skills::HostSkillPlan::Applied { unlisted, .. }) =
            &plan.process().host_skills
        else {
            panic!("{case}: {:?}", plan.process().host_skills);
        };
        assert_eq!(
            serde_json::to_value(unlisted).unwrap(),
            serde_json::json!(names),
            "{case}"
        );
    }

    let plan = room.compile_config(&machine, &mute("antigravity", "agy-mute"), Isolation::Host);
    assert_eq!(plan.mcp_capabilities, served(&[Capability::Subagents]));
    assert_eq!(
        plan.process().env.get("RIMZ_MCP_SERVE").map(String::as_str),
        Some(
            "rimz-lsp,rimz-shell,rimz-watch,rimz-agents,rimz-teams,rimz-workflow,rimz-loop,\
             rimz-message,rimz-ask,rimz-control,rimz-notes"
        )
    );
}

/// Every Antigravity launch carries the routine `command(<prefix>)` rules while the routine switch
/// is on and adds `mcp(rimz_tools/*)` exactly when the launch also serves RimZ's MCP server,
/// whether or not the profile has an `allowed-tools` list, and carries neither when the switch is
/// off.
#[test]
fn an_antigravity_allow_list_carries_the_served_tools_while_routine_is_on() {
    let room = Room::new();
    let routine_rules: Vec<String> = crate::agents::routine_rimz_prefixes()
        .iter()
        .map(|prefix| format!("command({prefix})"))
        .collect();
    let room_rules = [
        antigravity_write_rule(&room.state.root),
        antigravity_write_rule(&room.runtime.root),
        antigravity_write_rule(&room.runtime.shared_root),
    ];
    let expected = |prefix: &[&str], routine: bool, mcp_served: bool| {
        let mut rules: Vec<String> = prefix.iter().map(|rule| (*rule).to_owned()).collect();
        if routine {
            rules.extend(routine_rules.iter().cloned());
        }
        rules.extend(room_rules.iter().cloned());
        if routine && mcp_served && !rules.iter().any(|rule| rule == "mcp(rimz_tools/*)") {
            rules.push("mcp(rimz_tools/*)".to_owned());
        }
        Some(serde_json::json!(rules))
    };
    let allow = |routine: bool, tools: bool, mcps: Option<&[&str]>, rules: Option<&[&str]>| {
        let mut request = launch("antigravity", mcps, &[]);
        request.allowed_tools =
            rules.map(|rules| rules.iter().map(|rule| rule.parse().unwrap()).collect());
        let plan = room.compile(&switches(routine, tools), &request);
        flag_values(&plan.process().provider_argv, "--settings")
            .last()
            .map(|value| serde_json::from_str::<serde_json::Value>(value).unwrap())
            .and_then(|settings| settings.pointer("/permissions/allow").cloned())
    };
    let read = Some(&["Read"][..]);
    assert_eq!(
        allow(true, true, None, read),
        expected(&["read_file(*)"], true, true)
    );
    assert_eq!(
        allow(
            true,
            true,
            Some(&["rimz-lsp", "github"]),
            Some(&["Read", "mcp__github"])
        ),
        expected(&["read_file(*)", "mcp(github/*)"], true, true)
    );
    assert_eq!(
        allow(true, true, None, Some(&["mcp__rimz"])),
        expected(&["mcp(rimz_tools/*)"], true, true)
    );
    assert_eq!(
        allow(false, true, None, read),
        expected(&["read_file(*)"], false, false)
    );
    assert_eq!(allow(false, true, None, None), expected(&[], false, false));
    assert_eq!(
        allow(true, true, Some(&[]), read),
        expected(&["read_file(*)"], true, false)
    );
    assert_eq!(allow(true, false, None, None), expected(&[], true, false));
    assert_eq!(allow(true, true, None, None), expected(&[], true, true));
    assert_eq!(
        allow(true, true, None, Some(&["Glob"])),
        expected(&[], true, true)
    );
    assert_eq!(
        allow(true, true, None, Some(&[])),
        expected(&[], true, true)
    );
}

/// A `capabilities:` grant serves exactly its capabilities, each with its mark, and `mcps` keeps
/// only the user's own servers: absent it limits none, listed it keeps RimZ's server beside them.
/// A grant of no capability starts no server, and a kind without MCP servers takes a grant
/// silently.
#[test]
fn a_grant_serves_its_capabilities_and_mcps_keeps_the_users_servers() {
    let room = Room::new();
    let compile = |kind: &str, grant: &[&str], mcps: Option<&[&str]>| {
        let mut request = launch(kind, mcps, &[]);
        request.rimz_capabilities =
            Some(grant.iter().map(|entry| entry.parse().unwrap()).collect());
        room.compile(&switches(true, true), &request)
    };
    let granted_args = serde_json::json!([
        "mcp",
        "serve",
        "--only",
        "rimz-lsp",
        "--only",
        "rimz-watch",
        "--always",
        "rimz-lsp"
    ]);
    let grant = ["rimz-lsp:always", "rimz-watch"];
    let mut actual = Vec::new();
    for mcps in [None, Some(&["github"][..]), Some(&[][..])] {
        let plan = compile("claude", &grant, mcps);
        let argv = &plan.process().provider_argv;
        actual.push((
            claude_entry(argv).map(|(entry, _)| entry["args"].clone()),
            allowlist(&claude_settings(argv)),
            mcp_warnings(&plan),
        ));
    }
    assert_eq!(
        actual,
        [
            (Some(granted_args.clone()), None, Vec::new()),
            (
                Some(granted_args.clone()),
                Some(vec!["rimz".to_owned(), "github".to_owned()]),
                Vec::new()
            ),
            (
                Some(granted_args),
                Some(vec!["rimz".to_owned()]),
                Vec::new()
            ),
        ]
    );
    let none_granted = compile("claude", &[], None);
    assert_eq!(claude_entry(&none_granted.process().provider_argv), None);
    assert_eq!(
        allowlist(&claude_settings(&none_granted.process().provider_argv)),
        None
    );
    let plan = compile("pi", &grant, None);
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
}

/// A grant of every capability through `rimz` hands the provider `rimz`'s mark as an
/// `mcps: [rimz:<mark>]` list does: Codex's server-level `omit_tools_from` with no warning, and
/// Claude's server `alwaysLoad`. With the server off, the unapplied mark names `capabilities`.
#[test]
fn a_rimz_grant_marks_the_server_as_an_mcps_rimz_entry_does() {
    let room = Room::new();
    let mut actual = Vec::new();
    for mark in ["always", "deferred"] {
        let wildcard = format!("rimz:{mark}");
        let mut granted = launch("codex", None, &[]);
        granted.rimz_capabilities = Some(
            crate::mcp::catalog::Capability::ALL
                .iter()
                .map(|capability| capability.name())
                .chain([wildcard.as_str()])
                .map(|entry| entry.parse().unwrap())
                .collect(),
        );
        let listed = launch("codex", Some(&[wildcard.as_str()]), &[]);
        for kind in ["codex", "claude"] {
            let [granted, listed] = [&granted, &listed].map(|request| {
                let mut request = request.clone();
                request.kind = crate::ids::AgentKind::new_unchecked(kind);
                let plan = room.compile(&switches(true, true), &request);
                let argv = &plan.process().provider_argv;
                (
                    codex_omit(argv, "rimz"),
                    claude_entry(argv).map(|(entry, _)| entry["alwaysLoad"].clone()),
                    mcp_warnings(&plan),
                )
            });
            assert_eq!(granted, listed, "{kind} {mark}");
            actual.push(granted);
        }
    }
    let omit = |mode: &str| {
        Some(toml::Value::Array(
            (mode == "always")
                .then(|| toml::Value::String("deferred".to_owned()))
                .into_iter()
                .collect(),
        ))
    };
    assert_eq!(
        actual,
        [
            (omit("always"), None, Vec::new()),
            (None, Some(serde_json::json!(true)), Vec::new()),
            (omit("deferred"), None, Vec::new()),
            (None, Some(serde_json::json!(false)), Vec::new()),
        ]
    );
    let mut granted = launch("claude", None, &[]);
    granted.rimz_capabilities = Some(
        crate::mcp::catalog::Capability::ALL
            .iter()
            .map(|capability| capability.name())
            .chain(["rimz:deferred"])
            .map(|entry| entry.parse().unwrap())
            .collect(),
    );
    let plan = room.compile(&switches(true, false), &granted);
    assert_eq!(mcp_warnings(&plan), Vec::<String>::new());
    assert_eq!(
        unapplied(&plan),
        [
            "the capabilities entry `rimz:deferred` is not applied: RimZ's MCP server is off for \
             this launch"
        ]
    );
}

/// A prompt's `rimz(x)` reference reaches only what the grant names: a capability the merge base
/// would serve warns as unreachable once the grant leaves it out.
#[test]
fn a_grant_leaves_a_prompt_reference_outside_it_unreachable() {
    let room = Room::new();
    let unreachable = |grant: Option<&[&str]>| {
        let mut request = launch("claude", None, &[]);
        request.rimz_capabilities =
            grant.map(|grant| grant.iter().map(|entry| entry.parse().unwrap()).collect());
        request.system_prompt_file = Some(crate::config::PromptSource::Text {
            origin: room.project.path().join("granted.md"),
            text: "Read with rimz(lsp); wait with rimz(watch).".to_owned(),
        });
        room.compile(&switches(true, true), &request)
            .warnings
            .iter()
            .filter(|warning| matches!(warning, LaunchPlanWarning::UnreachableCapability(_)))
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(unreachable(None), Vec::<String>::new());
    assert_eq!(
        unreachable(Some(&["rimz-lsp"])),
        [
            "the system prompt names rimz(watch), which this launch reaches neither as a tool of \
          RimZ's MCP server nor as a callable skill; the agent starts without it"
        ]
    );
}

#[test]
fn prompt_rewrite_resolves_capabilities_and_skill_shorthand_by_reach() {
    let room = Room::new();
    let skills_root = Path::new(&room.ambient["CLAUDE_CONFIG_DIR"]).join("skills");
    for name in ["rimz-lsp", "rimz-watch", "rimz-reflect"] {
        let dir = skills_root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "---\nname: test\n---\nBody.\n").unwrap();
    }
    let body = "Tools: rimz(lsp), rimz(subagents), rimz(agents), rimz(teams), rimz(loop), \
                rimz(control), rimz(reflect), rimz(nope). Author: skill(rimz-lsp), \
                skill(rimz-notes), skill(other), mcp(custom), Skill(rimz-lsp), \
                Agent(explorer), subagent(explorer).";
    let mut request = launch("claude", None, &[]);
    request.system_prompt_file = Some(crate::config::PromptSource::Text {
        origin: room.project.path().join("prompt.md"),
        text: body.to_owned(),
    });

    let served = room.compile(&switches(true, true), &request);
    assert_eq!(
        served.prompt.composed.as_deref(),
        Some(
            "Tools: mcp(lsp), mcp(subagent), mcp(agent), mcp(team), mcp(schedule), \
             mcp(self_stop), mcp(self_compact), mcp(self_molt), \
             skill(rimz-reflect), rimz(nope). Author: mcp(lsp), mcp(notes), skill(other), \
             mcp(custom), Skill(rimz-lsp), Agent(explorer), subagent(explorer)."
        )
    );
    let unreachable = |plan: &LaunchPlan| -> Vec<String> {
        plan.warnings
            .iter()
            .filter_map(|warning| match warning {
                LaunchPlanWarning::UnreachableCapability(name) => Some(name.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(unreachable(&served), ["nope"]);

    let skills_only = room.compile(&switches(true, false), &request);
    assert_eq!(
        skills_only.prompt.composed.as_deref(),
        Some(
            "Tools: skill(rimz-lsp), rimz(subagents), rimz(agents), rimz(teams), rimz(loop), \
             rimz(control), skill(rimz-reflect), rimz(nope). Author: skill(rimz-lsp), \
             skill(rimz-notes), skill(other), mcp(custom), Skill(rimz-lsp), Agent(explorer), \
             subagent(explorer)."
        )
    );
    assert_eq!(
        unreachable(&skills_only),
        [
            "agents",
            "control",
            "loop",
            "nope",
            "notes",
            "subagents",
            "teams"
        ]
    );
}

#[test]
fn prompt_rewrite_reaches_every_prompt_channel_and_keeps_unmodified_author_files() {
    let room = Room::new();
    let home = Path::new(&room.ambient["HOME"]);
    let skill_dir = home.join(".rimz/skills/rimz-lsp");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: rimz-lsp\n---\nBody.\n",
    )
    .unwrap();

    // An on-disk `rimz-ask` skill never switches native asking off on an authored profile, whether
    // the model can call it or it is user-only.
    let ask_dir = home.join(".rimz/skills/rimz-ask");
    std::fs::create_dir_all(&ask_dir).unwrap();
    let mut asker: crate::config::MachineConfig = toml::from_str(&switches(true, false)).unwrap();
    asker.agents.profiles = toml::from_str("[asker]\nagent = 'claude'\n").unwrap();
    let mut ask = launch("claude", None, &[]);
    ask.identity.params.profile = Some("asker".to_owned());
    let native_ask_denied = |body: &str| {
        std::fs::write(ask_dir.join("SKILL.md"), body).unwrap();
        let plan = room.compile_config(&asker, &ask, Isolation::Host);
        let argv = &plan.process().provider_argv;
        argv.iter()
            .rposition(|arg| arg == "--disallowedTools")
            .is_some_and(|flag| {
                argv[flag + 1..]
                    .iter()
                    .take_while(|arg| !arg.starts_with('-'))
                    .any(|arg| arg == "AskUserQuestion")
            })
    };
    assert_eq!(
        [
            native_ask_denied("---\nname: rimz-ask\n---\nAsk.\n"),
            native_ask_denied("---\nname: rimz-ask\ndisable-model-invocation: true\n---\nAsk.\n"),
        ],
        [false, false]
    );
    std::fs::remove_dir_all(&ask_dir).unwrap();

    // Lone-file base on a path kind: rewritten text gets an artifact; untouched text keeps the
    // author's own file path.
    let rewritten_file = room.project.path().join("rewritten.md");
    std::fs::write(&rewritten_file, "Use rimz(lsp) here.\n").unwrap();
    let mut claude = launch("claude", None, &[]);
    claude.system_prompt_file = Some(rewritten_file.clone().into());
    let plan = room.compile(&switches(true, true), &claude);
    let artifact = plan
        .prompt
        .artifact
        .as_ref()
        .expect("rewritten lone file plans an artifact");
    assert_ne!(artifact, &rewritten_file);
    assert_eq!(
        flag_values(&plan.process().provider_argv, "--system-prompt-file"),
        [artifact.to_string_lossy().as_ref()]
    );
    prompt_compose::apply_system_prompt(&plan.prompt).unwrap();
    assert_eq!(
        std::fs::read_to_string(artifact).unwrap(),
        "Use mcp(lsp) here.\n"
    );

    let plain_file = room.project.path().join("plain.md");
    std::fs::write(&plain_file, "No shorthand here.\n").unwrap();
    claude.system_prompt_file = Some(plain_file.clone().into());
    let plain_plan = room.compile(&switches(true, true), &claude);
    assert_eq!(plain_plan.prompt.artifact, None);
    assert_eq!(
        flag_values(&plain_plan.process().provider_argv, "--system-prompt-file"),
        [plain_file.to_string_lossy().as_ref()]
    );

    let skill_file = room.project.path().join("skill-ref.md");
    std::fs::write(&skill_file, "Use skill(rimz-lsp) here.\n").unwrap();
    claude.system_prompt_file = Some(skill_file.clone().into());
    let unchanged_skill = room.compile(&switches(true, false), &claude);
    assert_eq!(unchanged_skill.prompt.artifact, None);
    assert_eq!(
        unchanged_skill.prompt.composed.as_deref(),
        Some("Use skill(rimz-lsp) here.\n")
    );
    assert!(
        !unchanged_skill
            .warnings
            .iter()
            .any(|warning| matches!(warning, LaunchPlanWarning::UnreachableCapability(_)))
    );

    let unreachable_skill_file = room.project.path().join("unreachable-skill-ref.md");
    std::fs::write(&unreachable_skill_file, "Use skill(rimz-notes) here.\n").unwrap();
    claude.system_prompt_file = Some(unreachable_skill_file.clone().into());
    let unreachable_skill = room.compile(&switches(true, false), &claude);
    assert_eq!(unreachable_skill.prompt.artifact, None);
    assert_eq!(
        unreachable_skill.prompt.composed.as_deref(),
        Some("Use skill(rimz-notes) here.\n")
    );
    assert!(
        unreachable_skill
            .warnings
            .iter()
            .any(|warning| matches!(warning, LaunchPlanWarning::UnreachableCapability(name) if name == "notes"))
    );

    // TextFlag kind (Pi): argv carries the rewritten text.
    let mut pi = launch("pi", None, &[]);
    pi.system_prompt_file = Some(rewritten_file.clone().into());
    let pi_plan = room.compile(&switches(true, true), &pi);
    assert_eq!(
        flag_values(&pi_plan.process().provider_argv, "--system-prompt"),
        ["Use mcp(lsp) here.\n"]
    );
    let pi_plan = room.compile(&switches(true, false), &pi);
    assert_eq!(
        flag_values(&pi_plan.process().provider_argv, "--system-prompt"),
        ["Use skill(rimz-lsp) here.\n"]
    );

    // AgentFile kind (Antigravity): the generated agent file carries the rewritten text.
    let mut agy = launch("antigravity", None, &[]);
    agy.system_prompt_file = Some(rewritten_file.clone().into());
    let agy_plan = room.compile(&switches(true, true), &agy);
    let agent_file = agy_plan.agent_file.as_ref().expect("agent file");
    let contents = String::from_utf8_lossy(&agent_file.bytes);
    assert!(contents.contains("Use mcp(lsp) here."), "{contents}");
    assert!(!contents.contains("rimz(lsp)"), "{contents}");

    // EnvConfigMember kind (OpenCode): artifact carries the rewritten text.
    let mut opencode = launch("opencode", None, &[]);
    opencode.system_prompt_file = Some(rewritten_file.into());
    let opencode_plan = room.compile(&switches(true, false), &opencode);
    assert_eq!(
        opencode_plan.prompt.composed.as_deref(),
        Some("Use skill(rimz-lsp) here.\n")
    );
    assert!(opencode_plan.prompt.artifact.is_some());
}

#[test]
fn system_prompt_digest_tracks_the_rewritten_text_across_reaches_and_replays() {
    let room = Room::new();
    let skills_root = Path::new(&room.ambient["CLAUDE_CONFIG_DIR"]).join("skills");
    let dir = skills_root.join("rimz-lsp");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "---\nname: rimz-lsp\n---\nBody.\n").unwrap();

    let prompt_file = room.project.path().join("digest.md");
    std::fs::write(&prompt_file, "Query with rimz(lsp).\n").unwrap();
    let mut req = launch("claude", None, &[]);
    req.system_prompt_file = Some(prompt_file.clone().into());

    let tool_a = room.compile(&switches(true, true), &req);
    let tool_b = room.compile(&switches(true, true), &req);
    let skill = room.compile(&switches(true, false), &req);
    assert_eq!(tool_a.system_prompt_digest, tool_b.system_prompt_digest);
    assert_ne!(tool_a.system_prompt_digest, skill.system_prompt_digest);

    for action in [
        ExecAction::Resume {
            session_id: "sess-1".into(),
            extra_args: Vec::new(),
        },
        ExecAction::Fork {
            session_id: "sess-1".into(),
            extra_args: Vec::new(),
        },
    ] {
        let mut replay = request("claude", action);
        replay.system_prompt_file = Some(prompt_file.clone().into());
        let plan = room.compile(&switches(true, true), &replay);
        assert_eq!(
            plan.prompt.composed.as_deref(),
            Some("Query with mcp(lsp).\n")
        );
        assert_eq!(plan.system_prompt_digest, tool_a.system_prompt_digest);
    }

    let plain_file = room.project.path().join("plain-digest.md");
    std::fs::write(&plain_file, "Plain text.\n").unwrap();
    req.system_prompt_file = Some(plain_file.into());
    assert_eq!(
        room.compile(&switches(true, true), &req)
            .system_prompt_digest,
        room.compile(&switches(true, false), &req)
            .system_prompt_digest
    );
}

#[test]
fn seat_added_rimz_message_is_settled_at_launch() {
    let room = Room::new();
    let home = Path::new(&room.ambient["HOME"]);
    let agents_home = home.join(".rimz");
    std::fs::create_dir_all(agents_home.join("agents")).unwrap();
    std::fs::create_dir_all(agents_home.join("teams")).unwrap();
    for kind in ["claude", "codex"] {
        std::fs::write(
            agents_home.join(format!("agents/{kind}.md")),
            "---\ndescription: Base.\n---\nBase.",
        )
        .unwrap();
    }
    std::fs::write(
        agents_home.join("agents/listed.md"),
        "---\ndescription: Listed.\nharness: claude\ntools: [Bash, Skill]\nskills: [work]\n---\nCraft.",
    )
    .unwrap();
    std::fs::write(
        agents_home.join("agents/empty.md"),
        "---\ndescription: Empty.\nharness: claude\ntools: [Bash, Skill]\nskills: []\n---\nCraft.",
    )
    .unwrap();
    std::fs::write(
        agents_home.join("teams/probe.md"),
        "---\nleader: judge\nstages: [Review]\nroles:\n  - profile: listed\n    role: judge\n    owns: [Review]\n  - profile: empty\n    role: scribe\n---\nPipeline.",
    )
    .unwrap();
    let write_skill = |path: PathBuf, body: &str| {
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("SKILL.md"), body).unwrap();
    };
    let lib_skills = agents_home.join("skills");
    write_skill(
        lib_skills.join("work"),
        "---\nname: work\ndescription: Work.\n---\nWork.\n",
    );

    let mut ambient = room.ambient.clone();
    ambient.insert("RIMZ_AGENTS_HOME".into(), agents_home.display().to_string());
    let named_claude = home.join(".claude-work");
    std::fs::create_dir_all(&named_claude).unwrap();
    let machine_toml = format!(
        "[agents]\nallow-routine-rimz = true\nrimz-mcp-server = false\n\
         [accounts.claude.work]\nhome = '{}'\n",
        named_claude.display()
    );
    let base_machine: crate::config::MachineConfig = toml::from_str(&machine_toml).unwrap();

    let load_defs = |check: bool| {
        let skill_check = if check {
            crate::config::definitions::SkillCheck::Check {
                env: &ambient,
                machine_isolation: Isolation::Host,
                cwd: None,
            }
        } else {
            crate::config::definitions::SkillCheck::Skip
        };
        let loaded = crate::config::definitions::load(
            &agents_home,
            skill_check,
            &base_machine.agents.commands,
            &agents_home.join("config.toml"),
            &base_machine.tiers,
            base_machine.harness.auto_compact_default(),
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        loaded
    };
    let seat_cell = |loaded: &crate::config::definitions::LoadedDefinitions,
                     spec: &str,
                     harness: Option<(&str, &str)>| {
        let mut selection = crate::config::Selection::default();
        if let Some((harness, model)) = harness {
            selection = selection
                .harness(Some(crate::agents::resolve_harness(harness).unwrap()))
                .model(Some(model));
        }
        let layout = crate::harness::spec::resolve_spec_with_selection(
            Some(spec),
            &loaded.agent_profiles,
            &loaded.agent_profiles,
            &base_machine.agents.commands,
            &loaded.teams,
            selection,
        )
        .unwrap();
        layout.agent_cells().next().unwrap().clone()
    };
    let try_compile = |loaded: &crate::config::definitions::LoadedDefinitions,
                       req: &ExecRequest,
                       isolation: Isolation| {
        let mut machine = base_machine.clone();
        machine.agents.profiles = loaded.agent_profiles.clone();
        machine.agents.teams = loaded.teams.clone();
        let effective = crate::config::effective::load_with_roots(
            &machine,
            room.project.path(),
            room.project.path(),
        )
        .unwrap();
        compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: req,
            cwd: room.project.path(),
            project_root: room.project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &room.runtime,
            state: &room.state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation,
            bwrap: isolation.is_scoped().then_some(Path::new("/usr/bin/bwrap")),
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
    };
    let launch_skill_names = |plan: &LaunchPlan| {
        plan.request
            .launch_skills(&plan.withheld_skills)
            .map(|skills| {
                skills
                    .into_iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>()
            })
    };

    // 1. Load with SkillCheck::Skip (scoped pane), no rimz-message on disk: Claude seats with
    //    `skills: [work]` and `skills: []` compile under Host and Scoped, dropping rimz-message.
    let skipped = load_defs(false);
    for (spec, expected) in [("probe.judge", vec!["work"]), ("probe.scribe", Vec::new())] {
        let cell = seat_cell(&skipped, spec, None);
        let req = ExecRequest::fresh(&cell, ExecIdentity::default(), None, false);
        for isolation in [Isolation::Host, Isolation::Scoped] {
            let plan = try_compile(&skipped, &req, isolation)
                .unwrap_or_else(|err| panic!("{spec} {isolation:?}: {err}"));
            assert_eq!(
                launch_skill_names(&plan),
                Some(expected.iter().map(|s| (*s).to_owned()).collect()),
                "{spec} {isolation:?}"
            );
            assert!(
                !plan
                    .rimz_reach
                    .iter()
                    .any(|(name, _)| name == "rimz-message"),
                "{spec} {isolation:?}: {:?}",
                plan.rimz_reach
            );
        }
        // Marker also survives ResumeLaunchPosture and swap::restart_cell.
        let posture = crate::harness::plan::ResumeLaunchPosture::from(&cell);
        let resumed_req = posture.exec_request(
            cell.kind.clone(),
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        );
        let plan = try_compile(&skipped, &resumed_req, Isolation::Host).unwrap();
        assert_eq!(
            launch_skill_names(&plan),
            Some(expected.iter().map(|s| (*s).to_owned()).collect()),
            "resumed {spec}"
        );
        let agent = crate::agents::AgentState::stub(
            cell.kind.as_str(),
            "seat",
            crate::agents::AgentStatus::Running,
        );
        let crate::harness::spec::Cell::Agent(restarted) = crate::launcher::swap::restart_cell(
            &agent,
            &crate::harness::resume::ResumePosture {
                launch: posture,
                degraded: None,
            },
        ) else {
            panic!("restart cell");
        };
        let restarted_req = ExecRequest::fresh(&restarted, ExecIdentity::default(), None, false);
        let plan = try_compile(&skipped, &restarted_req, Isolation::Host).unwrap();
        assert_eq!(
            launch_skill_names(&plan),
            Some(expected.iter().map(|s| (*s).to_owned()).collect()),
            "restarted {spec}"
        );
    }

    // 2. `--agent codex` rebase where only Claude's root has rimz-message: Codex compiles and drops
    //    rimz-message; when only Codex's root has it, Codex keeps and names it.
    let claude_msg = Path::new(&ambient["CLAUDE_CONFIG_DIR"]).join("skills/rimz-message");
    let codex_msg = home.join(".agents/skills/rimz-message");
    write_skill(
        claude_msg.clone(),
        "---\nname: rimz-message\ndescription: Message.\n---\nMessage.\n",
    );
    let checked = load_defs(true);
    let rebased = seat_cell(&checked, "probe.judge", Some(("codex", "gpt-5")));
    let rebased_req = ExecRequest::fresh(&rebased, ExecIdentity::default(), None, false);
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let plan = try_compile(&checked, &rebased_req, isolation)
            .unwrap_or_else(|err| panic!("codex rebase missing {isolation:?}: {err}"));
        assert_eq!(
            launch_skill_names(&plan),
            Some(vec!["work".to_owned()]),
            "codex rebase missing {isolation:?}"
        );
        assert!(
            !plan
                .rimz_reach
                .iter()
                .any(|(name, _)| name == "rimz-message"),
            "codex rebase missing {isolation:?}: {:?}",
            plan.rimz_reach
        );
    }
    std::fs::remove_dir_all(&claude_msg).unwrap();
    write_skill(
        codex_msg.clone(),
        "---\nname: rimz-message\ndescription: Message.\n---\nMessage.\n",
    );
    let checked = load_defs(true);
    let rebased = seat_cell(&checked, "probe.judge", Some(("codex", "gpt-5")));
    let rebased_req = ExecRequest::fresh(&rebased, ExecIdentity::default(), None, false);
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let plan = try_compile(&checked, &rebased_req, isolation)
            .unwrap_or_else(|err| panic!("codex rebase present {isolation:?}: {err}"));
        assert_eq!(
            launch_skill_names(&plan),
            Some(vec!["work".to_owned(), "rimz-message".to_owned()]),
            "codex rebase present {isolation:?}"
        );
        assert!(
            plan.rimz_reach
                .contains(&("rimz-message".to_owned(), "skill(rimz-message)".to_owned())),
            "codex rebase present {isolation:?}: {:?}",
            plan.rimz_reach
        );
        assert!(
            plan.prompt
                .composed
                .as_deref()
                .unwrap()
                .contains("skill(rimz-message)"),
            "codex rebase present {isolation:?}"
        );
    }
    std::fs::remove_dir_all(&codex_msg).unwrap();

    // 3. `--login work` where only the default login's root has rimz-message drops it, and where
    //    only `work`'s root has it lists it.
    let work_msg = named_claude.join("skills/rimz-message");
    write_skill(
        claude_msg.clone(),
        "---\nname: rimz-message\ndescription: Message.\n---\nMessage.\n",
    );
    let checked = load_defs(true);
    let cell = seat_cell(&checked, "probe.judge", None);
    let mut login_req = ExecRequest::fresh(&cell, ExecIdentity::default(), None, false);
    login_req.identity.params.login = Some("work".parse().unwrap());
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let plan = try_compile(&checked, &login_req, isolation)
            .unwrap_or_else(|err| panic!("login work missing {isolation:?}: {err}"));
        assert_eq!(launch_skill_names(&plan), Some(vec!["work".to_owned()]));
        assert!(
            !plan
                .rimz_reach
                .iter()
                .any(|(name, _)| name == "rimz-message")
        );
    }
    std::fs::remove_dir_all(&claude_msg).unwrap();
    write_skill(
        work_msg.clone(),
        "---\nname: rimz-message\ndescription: Message.\n---\nMessage.\n",
    );
    let checked = load_defs(true);
    let cell = seat_cell(&checked, "probe.judge", None);
    let mut login_req = ExecRequest::fresh(&cell, ExecIdentity::default(), None, false);
    login_req.identity.params.login = Some("work".parse().unwrap());
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let plan = try_compile(&checked, &login_req, isolation)
            .unwrap_or_else(|err| panic!("login work present {isolation:?}: {err}"));
        assert_eq!(
            launch_skill_names(&plan),
            Some(vec!["work".to_owned(), "rimz-message".to_owned()])
        );
        assert!(
            plan.rimz_reach
                .contains(&("rimz-message".to_owned(), "skill(rimz-message)".to_owned()))
        );
    }
    std::fs::remove_dir_all(&work_msg).unwrap();

    // 4. User-only copy on disk (loaded under SkillCheck::Skip): dropped silently, never callable
    //    and never named as reachable for Claude or Codex.
    let lib_msg = lib_skills.join("rimz-message");
    write_skill(
        lib_msg.clone(),
        "---\nname: rimz-message\ndescription: Message.\ndisable-model-invocation: true\n---\nMessage.\n",
    );
    std::fs::create_dir_all(lib_msg.join("agents")).unwrap();
    std::fs::write(
        lib_msg.join("agents/openai.yaml"),
        "policy:\n  allow_implicit_invocation: false\n",
    )
    .unwrap();
    let skipped = load_defs(false);
    for (label, agent_override) in [("claude", None), ("codex", Some(("codex", "gpt-5")))] {
        let cell = seat_cell(&skipped, "probe.judge", agent_override);
        let req = ExecRequest::fresh(&cell, ExecIdentity::default(), None, false);
        for isolation in [Isolation::Host, Isolation::Scoped] {
            let plan = try_compile(&skipped, &req, isolation)
                .unwrap_or_else(|err| panic!("user-only {label} {isolation:?}: {err}"));
            assert_eq!(
                launch_skill_names(&plan),
                Some(vec!["work".to_owned()]),
                "user-only {label} {isolation:?}"
            );
            assert!(
                !plan
                    .rimz_reach
                    .iter()
                    .any(|(name, _)| name == "rimz-message"),
                "user-only {label} {isolation:?}: {:?}",
                plan.rimz_reach
            );
            assert!(
                !plan
                    .prompt
                    .composed
                    .as_deref()
                    .unwrap()
                    .contains("skill(rimz-message)"),
                "user-only {label} {isolation:?}"
            );
            if isolation == Isolation::Host {
                let Some(crate::agents::skills::HostSkillPlan::Applied {
                    listed, unlisted, ..
                }) = &plan.process().host_skills
                else {
                    panic!(
                        "user-only {label} host plan: {:?}",
                        plan.process().host_skills
                    );
                };
                assert!(
                    !serde_json::to_value(listed)
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .contains(&serde_json::json!("rimz-message")),
                    "user-only {label} listed: {listed:?}"
                );
                assert!(
                    serde_json::to_value(unlisted)
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .contains(&serde_json::json!("rimz-message")),
                    "user-only {label} unlisted: {unlisted:?}"
                );
            }
        }
    }

    // 5. Installed callable copy on disk (loaded under SkillCheck::Skip): listed and reachable.
    write_skill(
        lib_msg.clone(),
        "---\nname: rimz-message\ndescription: Message.\n---\nMessage.\n",
    );
    std::fs::remove_file(lib_msg.join("agents/openai.yaml")).unwrap();
    let skipped = load_defs(false);
    let cell = seat_cell(&skipped, "probe.judge", None);
    let req = ExecRequest::fresh(&cell, ExecIdentity::default(), None, false);
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let plan = try_compile(&skipped, &req, isolation)
            .unwrap_or_else(|err| panic!("callable {isolation:?}: {err}"));
        assert_eq!(
            launch_skill_names(&plan),
            Some(vec!["work".to_owned(), "rimz-message".to_owned()]),
            "callable {isolation:?}"
        );
        assert!(
            plan.rimz_reach
                .contains(&("rimz-message".to_owned(), "skill(rimz-message)".to_owned())),
            "callable {isolation:?}: {:?}",
            plan.rimz_reach
        );
        assert!(
            plan.prompt
                .composed
                .as_deref()
                .unwrap()
                .contains("skill(rimz-message)"),
            "callable {isolation:?}"
        );
        if isolation == Isolation::Host {
            let Some(crate::agents::skills::HostSkillPlan::Applied { listed, .. }) =
                &plan.process().host_skills
            else {
                panic!("callable host plan: {:?}", plan.process().host_skills);
            };
            assert!(
                serde_json::to_value(listed)
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .contains(&serde_json::json!("rimz-message")),
                "callable listed: {listed:?}"
            );
        }
    }
    std::fs::remove_dir_all(&lib_msg).unwrap();

    // 6. Older wire request (no seat marker) and author-written `skills: [rimz-message]` still
    //    refuse when rimz-message is missing on disk.
    let mut legacy_src = ExecRequest::bare_launch(AgentKind::new_unchecked("claude"), Vec::new());
    legacy_src.skills = Some(vec![
        "work".parse().unwrap(),
        "rimz-message".parse().unwrap(),
    ]);
    let legacy_json = serde_json::to_value(&legacy_src).unwrap();
    assert!(legacy_json.get("seat_consensus_skill").is_none());
    let legacy: ExecRequest = serde_json::from_value(legacy_json).unwrap();
    assert!(!legacy.seat_consensus_skill);
    for isolation in [Isolation::Host, Isolation::Scoped] {
        assert!(
            try_compile(&skipped, &legacy, isolation).is_err(),
            "legacy wire request must refuse missing skill ({isolation:?})"
        );
    }
    std::fs::write(
        agents_home.join("teams/probe.md"),
        "---\nleader: judge\nstages: [Review]\nroles:\n  - profile: listed\n    role: judge\n    owns: [Review]\n    skills: [work, rimz-message]\n---\nPipeline.",
    )
    .unwrap();
    let authored_skipped = load_defs(false);
    let authored_cell = seat_cell(&authored_skipped, "probe.judge", None);
    let authored_req = ExecRequest::fresh(&authored_cell, ExecIdentity::default(), None, false);
    for isolation in [Isolation::Host, Isolation::Scoped] {
        assert!(
            try_compile(&authored_skipped, &authored_req, isolation).is_err(),
            "author-written rimz-message must refuse when missing ({isolation:?})"
        );
    }
}

/// Settling a seat-added `rimz-message` entry and discovering `reminders.rimz_skills` read
/// the same effective environment the two skill enforcers read: login env extended with the
/// trusted project `[[agents]]` env, while a named-login override still wins, an untrusted
/// project's env is never read, and earlier `compile` refusals keep their order.
#[test]
fn seat_added_rimz_message_reads_trusted_project_env() {
    if std::env::var_os("RIMZ_TEST_SEAT_TRUSTED_ENV").is_none() {
        let rimz_home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "harness::launch_plan::tests::mcp::seat_added_rimz_message_reads_trusted_project_env",
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", rimz_home.path().join(".rimz"))
            .env("RIMZ_TEST_SEAT_TRUSTED_ENV", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let room = Room::new();
    let home = Path::new(&room.ambient["HOME"]);
    let agents_home = home.join(".rimz");
    std::fs::create_dir_all(agents_home.join("agents")).unwrap();
    std::fs::create_dir_all(agents_home.join("teams")).unwrap();
    std::fs::write(
        agents_home.join("agents/claude.md"),
        "---\ndescription: Base.\n---\nBase.",
    )
    .unwrap();
    std::fs::write(
        agents_home.join("agents/listed.md"),
        "---\ndescription: Listed.\nharness: claude\ntools: [Bash, Skill]\nskills: [work]\n---\nCraft.",
    )
    .unwrap();
    std::fs::write(
        agents_home.join("teams/probe.md"),
        "---\nleader: judge\nstages: [Review]\nroles:\n  - profile: listed\n    role: judge\n    owns: [Review]\n---\nPipeline.",
    )
    .unwrap();
    let write_skill = |path: &Path, body: &str| {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("SKILL.md"), body).unwrap();
    };
    write_skill(
        &agents_home.join("skills/work"),
        "---\nname: work\ndescription: Work.\n---\nWork.\n",
    );

    let mut ambient = room.ambient.clone();
    ambient.insert("RIMZ_AGENTS_HOME".into(), agents_home.display().to_string());
    let unmoved_claude = PathBuf::from(&ambient["CLAUDE_CONFIG_DIR"]);
    let moved_claude = home.join(".claude-project");
    let named_claude = home.join(".claude-work");
    std::fs::create_dir_all(&unmoved_claude).unwrap();
    std::fs::create_dir_all(&moved_claude).unwrap();
    std::fs::create_dir_all(&named_claude).unwrap();

    let machine_toml = format!(
        "[agents]\nallow-routine-rimz = true\nrimz-mcp-server = false\n\
         [accounts.claude.work]\nhome = '{}'\n",
        named_claude.display()
    );
    let base_machine: crate::config::MachineConfig = toml::from_str(&machine_toml).unwrap();
    let loaded = crate::config::definitions::load(
        &agents_home,
        crate::config::definitions::SkillCheck::Skip,
        &base_machine.agents.commands,
        &agents_home.join("config.toml"),
        &base_machine.tiers,
        base_machine.harness.auto_compact_default(),
    );
    assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
    let layout = crate::harness::spec::resolve_spec_with_selection(
        Some("probe.judge"),
        &loaded.agent_profiles,
        &loaded.agent_profiles,
        &base_machine.agents.commands,
        &loaded.teams,
        crate::config::Selection::default(),
    )
    .unwrap();
    let cell = layout.agent_cells().next().unwrap().clone();
    assert!(cell.seat_consensus_skill);

    let mut machine = base_machine.clone();
    machine.agents.profiles = loaded.agent_profiles.clone();
    machine.agents.teams = loaded.teams.clone();

    let try_compile = |req: &ExecRequest, isolation: Isolation| {
        let effective = crate::config::effective::load_with_roots(
            &machine,
            room.project.path(),
            room.project.path(),
        )
        .unwrap();
        compile(LaunchPlanInputs {
            recorded_system_prompt_digest: None,
            request: req,
            cwd: room.project.path(),
            project_root: room.project.path(),
            rimz_bin: Path::new("/bin/rimz"),
            runtime: &room.runtime,
            state: &room.state,
            effective: Some(&effective),
            machine: &machine,
            accounts: &machine.accounts,
            isolation,
            bwrap: isolation.is_scoped().then_some(Path::new("/usr/bin/bwrap")),
            agents: Ok(&crate::store::runtime::AuditRows::default()),
            ambient_env: &ambient,
            agent_shell: None,
            hibernate: false,
            host_mnt_ns: None,
            host_relay: None,
        })
    };
    let launch_skill_names = |plan: &LaunchPlan| {
        plan.request
            .launch_skills(&plan.withheld_skills)
            .map(|skills| {
                skills
                    .into_iter()
                    .map(|skill| skill.to_string())
                    .collect::<Vec<_>>()
            })
    };

    // Configure a trusted project env that moves CLAUDE_CONFIG_DIR.
    std::fs::create_dir_all(room.project.path().join(".rimz")).unwrap();
    std::fs::write(
        room.project.path().join(".rimz/config.toml"),
        format!(
            "[[agents]]\nname = 'claude'\nenv = {{ CLAUDE_CONFIG_DIR = '{}' }}\n",
            moved_claude.display()
        ),
    )
    .unwrap();
    crate::trust::grant_with_roots(room.project.path(), &crate::disk::paths::rimz_home()).unwrap();

    let msg_body = "---\nname: rimz-message\ndescription: Message.\n---\nMessage.\n";
    let moved_msg = moved_claude.join("skills/rimz-message");
    let unmoved_msg = unmoved_claude.join("skills/rimz-message");
    let named_msg = named_claude.join("skills/rimz-message");
    let req = ExecRequest::fresh(&cell, ExecIdentity::default(), None, false);

    // 1. Skill installed only under the moved root: kept, listed, prompt names skill(rimz-message).
    write_skill(&moved_msg, msg_body);
    let mut moved_outcomes = Vec::new();
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let outcome = try_compile(&req, isolation).map(|plan| {
            let skills = launch_skill_names(&plan);
            let reach_has_msg = plan
                .rimz_reach
                .contains(&("rimz-message".to_owned(), "skill(rimz-message)".to_owned()));
            let prompt_names_skill = plan
                .prompt
                .composed
                .as_deref()
                .is_some_and(|text| text.contains("skill(rimz-message)"));
            let host_listed = matches!(
                &plan.process().host_skills,
                Some(crate::agents::skills::HostSkillPlan::Applied { listed, .. })
                    if serde_json::to_value(listed)
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .contains(&serde_json::json!("rimz-message"))
            );
            (
                isolation,
                skills,
                reach_has_msg,
                prompt_names_skill,
                host_listed,
            )
        });
        moved_outcomes.push(outcome.map_err(|err| format!("{isolation:?}: {err}")));
    }
    assert_eq!(
        moved_outcomes,
        vec![
            Ok((
                Isolation::Host,
                Some(vec!["work".to_owned(), "rimz-message".to_owned()]),
                true,
                true,
                true,
            )),
            Ok((
                Isolation::Scoped,
                Some(vec!["work".to_owned(), "rimz-message".to_owned()]),
                true,
                true,
                false,
            )),
        ]
    );
    std::fs::remove_dir_all(&moved_msg).unwrap();

    // 2. Skill installed only under the unmoved root: dropped, launch compiles cleanly.
    write_skill(&unmoved_msg, msg_body);
    let mut unmoved_outcomes = Vec::new();
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let outcome = try_compile(&req, isolation).map(|plan| {
            let skills = launch_skill_names(&plan);
            let reach_has_msg = plan
                .rimz_reach
                .iter()
                .any(|(name, _)| name == "rimz-message");
            let prompt_names_skill = plan
                .prompt
                .composed
                .as_deref()
                .is_some_and(|text| text.contains("skill(rimz-message)"));
            (isolation, skills, reach_has_msg, prompt_names_skill)
        });
        unmoved_outcomes.push(outcome.map_err(|err| format!("{isolation:?}: {err}")));
    }
    assert_eq!(
        unmoved_outcomes,
        vec![
            Ok((Isolation::Host, Some(vec!["work".to_owned()]), false, false)),
            Ok((
                Isolation::Scoped,
                Some(vec!["work".to_owned()]),
                false,
                false
            )),
        ]
    );
    std::fs::remove_dir_all(&unmoved_msg).unwrap();

    // 3. Named-login override still wins over trusted project env.
    write_skill(&moved_msg, msg_body);
    let mut named_req = req.clone();
    named_req.identity.params.login = Some("work".parse().unwrap());
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let plan = try_compile(&named_req, isolation)
            .unwrap_or_else(|err| panic!("named login over moved root ({isolation:?}): {err}"));
        assert_eq!(
            launch_skill_names(&plan),
            Some(vec!["work".to_owned()]),
            "named login must ignore moved root ({isolation:?})"
        );
        assert!(
            !plan
                .rimz_reach
                .iter()
                .any(|(name, _)| name == "rimz-message"),
            "named login reach ({isolation:?}): {:?}",
            plan.rimz_reach
        );
    }
    std::fs::remove_dir_all(&moved_msg).unwrap();
    write_skill(&named_msg, msg_body);
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let plan = try_compile(&named_req, isolation)
            .unwrap_or_else(|err| panic!("named login own root ({isolation:?}): {err}"));
        assert_eq!(
            launch_skill_names(&plan),
            Some(vec!["work".to_owned(), "rimz-message".to_owned()]),
            "named login own root ({isolation:?})"
        );
        assert!(
            plan.rimz_reach
                .contains(&("rimz-message".to_owned(), "skill(rimz-message)".to_owned())),
            "named login own root reach ({isolation:?}): {:?}",
            plan.rimz_reach
        );
    }
    std::fs::remove_dir_all(&named_msg).unwrap();

    // 4. The project env moves only RIMZ_AGENTS_HOME: the RimZ skill chain follows it.
    let moved_agents = home.join(".rimz-project");
    write_skill(
        &moved_agents.join("skills/work"),
        "---\nname: work\ndescription: Work.\n---\nWork.\n",
    );
    write_skill(&moved_agents.join("skills/rimz-message"), msg_body);
    std::fs::write(
        room.project.path().join(".rimz/config.toml"),
        format!(
            "[[agents]]\nname = 'claude'\nenv = {{ RIMZ_AGENTS_HOME = '{}' }}\n",
            moved_agents.display()
        ),
    )
    .unwrap();
    crate::trust::grant_with_roots(room.project.path(), &crate::disk::paths::rimz_home()).unwrap();
    for isolation in [Isolation::Host, Isolation::Scoped] {
        let plan = try_compile(&req, isolation)
            .unwrap_or_else(|err| panic!("moved agents home ({isolation:?}): {err}"));
        assert_eq!(
            launch_skill_names(&plan),
            Some(vec!["work".to_owned(), "rimz-message".to_owned()]),
            "moved agents home ({isolation:?})"
        );
        assert!(
            plan.rimz_reach
                .contains(&("rimz-message".to_owned(), "skill(rimz-message)".to_owned())),
            "moved agents home reach ({isolation:?}): {:?}",
            plan.rimz_reach
        );
    }

    // 5. Untrusted project env is never read and trust refusal stays behind earlier refusals.
    let untrusted_claude = home.join(".claude-untrusted");
    std::fs::create_dir_all(&untrusted_claude).unwrap();
    write_skill(&untrusted_claude.join("skills/rimz-message"), msg_body);
    std::fs::write(
        room.project.path().join(".rimz/config.toml"),
        format!(
            "[[agents]]\nname = 'claude'\nenv = {{ CLAUDE_CONFIG_DIR = '{}' }}\n",
            untrusted_claude.display()
        ),
    )
    .unwrap();
    let blocked = try_compile(&req, Isolation::Host)
        .err()
        .expect("must refuse");
    assert!(
        matches!(
            blocked,
            LaunchPlanErr::Process(launch::AgentProcessStageErr::Compile(
                launch::AgentProcessCompileErr::BlockedEnv { .. }
            ))
        ),
        "expected BlockedEnv, got: {blocked:?}"
    );
    let mut bad_prompt_req = req.clone();
    bad_prompt_req.action.extra_args_mut().extend([
        "--append-system-prompt-file".to_owned(),
        room.project
            .path()
            .join("missing-native-prompt.md")
            .display()
            .to_string(),
    ]);
    let earlier = try_compile(&bad_prompt_req, Isolation::Host)
        .err()
        .expect("must refuse");
    assert!(
        matches!(earlier, LaunchPlanErr::Prompt(_)),
        "trust refusal must not jump ahead of prompt digest refusal: {earlier:?}"
    );
}

/// A launch on a built-in harness base, as a definition with no home or pack base or as a bare kind
/// launch, keeps native delegation on every kind, as the official program does; one on a home
/// harness base loses native delegation where a child is launchable, unless the base's tools list
/// names `Agent`, which then outranks RimZ's serve-everything default and warns once per compile.
/// Every launch outside a launched subagent or a non-leader team seat keeps the provider's own
/// question picker beside `rimz-ask` (where its tools list does not omit it), with no warning;
/// subagents and non-leader seats lose the picker on every base.
#[test]
fn built_in_bases_keep_native_delegation_and_non_denied_launches_keep_native_ask() {
    let native = |plan: &LaunchPlan, kind: &str| -> (bool, bool) {
        let argv = &plan.process().provider_argv;
        match kind {
            "claude" => {
                let denied = |tool: &str| {
                    argv.iter().enumerate().any(|(index, arg)| {
                        arg == "--disallowedTools"
                            && argv[index + 1..]
                                .iter()
                                .take_while(|arg| !arg.starts_with('-'))
                                .any(|value| value.split(',').any(|name| name == tool))
                    })
                };
                (!denied("AskUserQuestion"), !denied("Agent"))
            }
            "codex" => {
                let off = |key: &str| {
                    argv.windows(2)
                        .any(|pair| pair[0] == "-c" && pair[1] == format!("{key}=false"))
                };
                let ask_off = [
                    "features.default_mode_request_user_input",
                    "tools.experimental_request_user_input.enabled",
                ]
                .map(off);
                assert_eq!(ask_off[0], ask_off[1], "both question keys move together");
                (!ask_off[0], !off("agents.enabled"))
            }
            _ => {
                let file = plan
                    .agent_file
                    .as_ref()
                    .expect("a fresh agy launch writes its file");
                let text = String::from_utf8_lossy(&file.bytes).into_owned();
                let tools = text
                    .lines()
                    .find(|line| line.starts_with("tools: "))
                    .unwrap();
                (
                    tools.contains("ask_question"),
                    tools.contains("invoke_subagent"),
                )
            }
        }
    };
    let compile_with = |bases: &[(&str, &str)],
                        spec: Option<&str>,
                        kind: &str,
                        subagent: bool,
                        server: bool| {
        let room = Room::new();
        let agents_home = Path::new(&room.ambient["HOME"]).join(".rimz");
        let mut files = vec![
            ("subagents/helper.md", "harness: claude".to_owned()),
            ("agents/worker-claude.md", "harness: claude".to_owned()),
            ("agents/worker-codex.md", "harness: codex".to_owned()),
            (
                "agents/worker-antigravity.md",
                "harness: antigravity".to_owned(),
            ),
        ];
        let teams: Vec<_> = ["claude", "codex", "antigravity"]
            .map(|kind| {
                format!(
                    "teams/crew-{kind}.md\0---\nleader: lead\nstages: [Build]\nroles:\n  - profile: \
                     worker-{kind}\n    role: lead\n    owns: [Build]\n  - profile: worker-{kind}\n    \
                     role: coder\n---\nCrew."
                )
            })
            .into();
        for team in &teams {
            let (path, text) = team.split_once('\0').unwrap();
            let path = agents_home.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        files.extend(bases.iter().map(|(path, head)| (*path, (*head).to_owned())));
        for (path, head) in files {
            let path = agents_home.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                path,
                format!("---\ndescription: Probe.\n{head}\n---\nCraft."),
            )
            .unwrap();
        }
        let mut machine: crate::config::MachineConfig =
            toml::from_str(&switches(true, server)).unwrap();
        let loaded = crate::config::definitions::load(
            &agents_home,
            crate::config::definitions::SkillCheck::Skip,
            &machine.agents.commands,
            &agents_home.join("config.toml"),
            &machine.tiers,
            machine.harness.auto_compact_default(),
        );
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        machine.agents.profiles = loaded.agent_profiles.clone();
        machine.subagents.profiles = loaded.subagent_profiles.clone();
        machine.agents.teams = loaded.teams.clone();
        let mut request = launch(kind, None, &[]);
        request.subagent = subagent;
        if let Some(spec) = spec {
            let layout = crate::harness::spec::resolve_spec_with_selection(
                Some(spec),
                &loaded.agent_profiles,
                &loaded.agent_profiles,
                &machine.agents.commands,
                &loaded.teams,
                crate::config::Selection::default(),
            )
            .unwrap();
            let cell = layout.agent_cells().next().unwrap();
            request.identity.params = cell.launch.clone();
            // The launcher stamps a seat's team on its params; the layout cell carries none.
            if let Some((team, _)) = spec.split_once('.') {
                request.identity.params.team = Some(team.to_owned());
            }
            request.tools.clone_from(&cell.tools);
            request
                .rimz_capabilities
                .clone_from(&cell.rimz_capabilities);
            request.no_skill_tool = cell.no_skill_tool;
            request
                .system_prompt_file
                .clone_from(&cell.system_prompt_file);
        }
        if kind == "antigravity" && request.system_prompt_file.is_none() {
            request.system_prompt_file = Some(crate::config::PromptSource::Text {
                origin: room.project.path().join("prompt.md"),
                text: "Prompt.\n".to_owned(),
            });
        }
        room.compile_config(&machine, &request, Isolation::Host)
    };
    let compile = |bases: &[(&str, &str)], spec: Option<&str>, kind: &str, subagent: bool| {
        compile_with(bases, spec, kind, subagent, true)
    };
    let home_bases = [
        ("agents/claude.md", "tools: [Bash, Read, Skill]"),
        ("agents/codex.md", "tools: [Bash, Read, Skill]"),
        ("agents/antigravity.md", "tools: [Read]"),
    ];
    let open_home_bases = [
        (
            "agents/claude.md",
            "tools: [Bash, Read, AskUserQuestion, Skill]",
        ),
        (
            "agents/codex.md",
            "tools: [Bash, Read, AskUserQuestion, Skill]",
        ),
        ("agents/antigravity.md", "tools: [Read, AskUserQuestion]"),
    ];
    let naming_bases = [
        (
            "agents/claude.md",
            "tools: [Bash, Read, AskUserQuestion, Agent, Skill]",
        ),
        ("agents/codex.md", "tools: [Bash, Read, Skill]"),
        (
            "agents/antigravity.md",
            "tools: [Read, AskUserQuestion, Agent]",
        ),
    ];
    let native_wins = |plan: &LaunchPlan| {
        plan.warnings
            .iter()
            .filter(|warning| matches!(warning, LaunchPlanWarning::NativeToolWins(_)))
            .count()
    };
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for kind in ["claude", "codex", "antigravity"] {
        let worker = format!("worker-{kind}");
        let (lead, coder) = (format!("crew-{kind}.lead"), format!("crew-{kind}.coder"));
        // On a home base whose tools list omits AskUserQuestion, Antigravity renders `tools:` in
        // its agent file without `ask_question`. For Claude and Codex, `compile_with` does not put
        // rendered tool argv into `provider_argv`, so `native` measures only native ask denial in
        // `configure_launch_args` (subagents and non-leader seats); in production a `tools:` list
        // without `AskUserQuestion` renders no picker on either kind.
        let home_kept = if kind == "antigravity" {
            (false, false)
        } else {
            (true, false)
        };
        // Codex's naming base omits `Agent`, so native delegation is disabled while the picker
        // stays un-disabled.
        let named = if kind == "codex" {
            (true, false)
        } else {
            (true, true)
        };
        let seat_named = (false, named.1);
        for (case, bases, spec, subagent, kept, owed) in [
            ("bare", &[][..], None, false, (true, true), 0),
            (
                "built-in base",
                &[][..],
                Some(worker.as_str()),
                false,
                (true, true),
                0,
            ),
            (
                "open home base",
                &open_home_bases[..],
                Some(worker.as_str()),
                false,
                (true, false),
                0,
            ),
            (
                "home base",
                &home_bases[..],
                Some(worker.as_str()),
                false,
                home_kept,
                0,
            ),
            (
                "bare on home base",
                &home_bases[..],
                Some(kind),
                false,
                home_kept,
                0,
            ),
            // A launched subagent puts its question in its result and cannot delegate, so it
            // loses both native tools on every base.
            (
                "subagent on built-in base",
                &[][..],
                Some(worker.as_str()),
                true,
                (false, false),
                0,
            ),
            // Only the leader reaches the user, so a seat beside it loses its own question
            // tool on every base.
            (
                "leader on built-in base",
                &[][..],
                Some(lead.as_str()),
                false,
                (true, true),
                0,
            ),
            (
                "leader on open home base",
                &open_home_bases[..],
                Some(lead.as_str()),
                false,
                (true, false),
                0,
            ),
            (
                "seat on built-in base",
                &[][..],
                Some(coder.as_str()),
                false,
                (false, true),
                0,
            ),
            (
                "seat on home base",
                &home_bases[..],
                Some(coder.as_str()),
                false,
                (false, false),
                0,
            ),
            (
                "home base naming the native tools",
                &naming_bases[..],
                Some(worker.as_str()),
                false,
                named,
                usize::from(named.1),
            ),
            (
                "bare on home base naming the native tools",
                &naming_bases[..],
                Some(kind),
                false,
                named,
                usize::from(named.1),
            ),
            (
                "subagent on home base naming the native tools",
                &naming_bases[..],
                Some(worker.as_str()),
                true,
                (false, false),
                0,
            ),
            (
                "seat on home base naming the native tools",
                &naming_bases[..],
                Some(coder.as_str()),
                false,
                seat_named,
                usize::from(seat_named.1),
            ),
        ] {
            let plan = compile(bases, spec, kind, subagent);
            actual.push((kind, case, native(&plan, kind), native_wins(&plan)));
            expected.push((kind, case, kept, owed));
        }
    }
    assert_eq!(actual, expected);
    let messages = |plan: &LaunchPlan| -> Vec<String> {
        plan.warnings
            .iter()
            .filter_map(|warning| match warning {
                LaunchPlanWarning::NativeToolWins(message) => Some(message.clone()),
                _ => None,
            })
            .collect()
    };
    // `ask` beside `rimz` in `capabilities:` keeps the picker and serves `rimz-ask` with no
    // warning.
    let granted = compile(
        &[("agents/claude.md", "capabilities: [read, ask, rimz]")],
        Some("claude"),
        "claude",
        false,
    );
    assert_eq!(messages(&granted), Vec::<String>::new());
    assert!(native(&granted, "claude").0);
    // A bare launch on a harness base whose own `tools:` names `Agent` beside default `mcps` warns
    // in its words.
    let kind_base = compile(
        &[("agents/claude.md", "tools: [Bash, Read, Agent, Skill]")],
        Some("claude"),
        "claude",
        false,
    );
    let [message] = messages(&kind_base).try_into().unwrap();
    assert!(
        message.contains(
            "/.rimz/agents/claude.md lists `Agent` in `tools:` and gets `rimz-subagents`"
        ),
        "{message}"
    );
    assert!(native(&kind_base, "claude").1);
    // A blanket that reaches `rimz-subagents` neither served nor as a skill keeps `Agent`
    // without a warning.
    for (tools, warned) in [
        ("tools: [Bash, Read, Agent]", 0),
        ("tools: [Bash, Read, Agent, Skill]", 1),
    ] {
        let plan = compile_with(
            &[("agents/claude.md", tools)],
            Some("claude"),
            "claude",
            false,
            false,
        );
        assert_eq!(
            (native(&plan, "claude").1, messages(&plan).len()),
            (true, warned),
            "{tools}"
        );
    }
}

/// A launch whose call record carries `answer_type` is served `rimz-submit` up front on a fresh
/// launch and on a resume, even with lists that name no RimZ group at all; launches without a
/// schema record (none, timeout-only, fork with a new launch id, or a torn record) never get it
/// and do not fail compile. The Answer reminder section names the `submit` tool alone when
/// served and `rimz submit` alone when not.
#[test]
fn a_schema_launch_is_served_submit_up_front_and_its_reminder_names_only_the_way_it_has() {
    use crate::mcp::catalog::Capability;
    let room = Room::new();
    let on = switches(true, true);
    let off = switches(true, false);
    let schema = crate::harness::block::Schema::parse("{ verdict: any }").unwrap();
    let now = jiff::Timestamp::now();
    let with_schema = crate::store::call::CallRecord {
        launch_id: "launch-schema".into(),
        seats: Vec::new(),
        stay: false,
        rest_secs: None,
        rest_booked_at: None,
        answer_type: Some(schema.as_str().to_owned()),
        created_at: now,
        deadline: None,
        answer: None,
        asked: None,
        timed_out_at: None,
    };
    crate::store::call::create(&room.state, &with_schema).unwrap();
    let timeout_only = crate::store::call::CallRecord {
        launch_id: "launch-timeout-only".into(),
        answer_type: None,
        deadline: Some(now + std::time::Duration::from_secs(600)),
        ..with_schema.clone()
    };
    crate::store::call::create(&room.state, &timeout_only).unwrap();
    std::fs::write(
        room.state.calls_dir.join("launch-torn.json"),
        b"{\"launch_id\":",
    )
    .unwrap();

    // Fresh launch with empty mcps list still serves rimz-submit up front and names `submit` alone.
    let mut fresh = launch("claude", Some(&[]), &[]);
    fresh.identity.launch_id = Some("launch-schema".into());
    fresh.reminder_section = Some(crate::harness::launch_reminders::answer_section(&schema));
    let plan = room.compile(&on, &fresh);
    assert_eq!(plan.mcp_capabilities, vec![Capability::Submit]);
    let (entry, _) = claude_entry(&plan.process().provider_argv).expect("rimz server entry");
    assert_eq!(
        entry["args"],
        serde_json::json!([
            "mcp",
            "serve",
            "--only",
            "rimz-submit",
            "--always",
            "rimz-submit"
        ])
    );
    let reminder = &plan.process().reminder;
    assert!(
        reminder.contains("the `submit` tool") && !reminder.contains("rimz submit"),
        "served Answer reminder names the tool alone: {reminder}"
    );

    // Resume keeps the launch id and so keeps rimz-submit up front even with mcps = [].
    let mut resumed = request(
        "claude",
        ExecAction::Resume {
            session_id: "sess-1".into(),
            extra_args: Vec::new(),
        },
    );
    resumed.mcps = Some(Vec::new());
    resumed.identity.launch_id = Some("launch-schema".into());
    let plan = room.compile(&on, &resumed);
    assert_eq!(plan.mcp_capabilities, vec![Capability::Submit]);

    // Server off: not served rimz-submit, Answer reminder names `rimz submit` alone.
    let plan = room.compile(&off, &fresh);
    assert!(plan.mcp_capabilities.is_empty());
    let reminder = &plan.process().reminder;
    assert!(
        reminder.contains("`rimz submit '<answer>'`")
            && !reminder.contains("the `submit` tool")
            && !reminder.contains("later `submit`"),
        "unserved Answer reminder names the command alone: {reminder}"
    );

    // Kind without MCP server: Answer reminder names `rimz submit` alone.
    let mut no_mcp = launch("qwen", None, &[]);
    no_mcp.identity.launch_id = Some("launch-schema".into());
    no_mcp.reminder_section = Some(crate::harness::launch_reminders::answer_section(&schema));
    let plan = room.compile(&on, &no_mcp);
    assert!(plan.mcp_capabilities.is_empty());
    let reminder = &plan.process().reminder;
    assert!(
        reminder.contains("`rimz submit '<answer>'`") && !reminder.contains("the `submit` tool"),
        "non-MCP kind Answer reminder names the command alone: {reminder}"
    );

    // A staged team's role seat that also carries an answer schema is served both rimz-blackboard
    // and rimz-submit up front, even with mcps = [].
    let mut seated_schema = seat("claude", Some(&[]));
    seated_schema.identity.launch_id = Some("launch-schema".into());
    let plan = room.compile_config(&teams(true, true), &seated_schema, Isolation::Host);
    assert_eq!(
        plan.mcp_capabilities,
        vec![Capability::Blackboard, Capability::Submit]
    );
    let (entry, _) = claude_entry(&plan.process().provider_argv).expect("rimz server entry");
    assert_eq!(
        entry["args"],
        serde_json::json!([
            "mcp",
            "serve",
            "--only",
            "rimz-blackboard",
            "--only",
            "rimz-submit",
            "--always",
            "rimz-blackboard",
            "--always",
            "rimz-submit"
        ])
    );

    // Launches with no schema record (none, timeout-only, fork new id, torn record) never get it
    // and never fail compile.
    for id in [
        None,
        Some("launch-timeout-only"),
        Some("launch-fork-new"),
        Some("launch-torn"),
    ] {
        let mut req = launch("claude", Some(&[]), &[]);
        req.identity.launch_id = id.map(str::to_owned);
        let plan = room.compile(&on, &req);
        assert!(
            !plan.mcp_capabilities.contains(&Capability::Submit),
            "launch {id:?} must not serve rimz-submit: {:?}",
            plan.mcp_capabilities
        );
    }
}
