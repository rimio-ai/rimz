use std::collections::BTreeSet;
use std::sync::Arc;

use rimz::agents::{AgentLifecycleObservation, LifecycleSignal};
use rimz::store::event::EventEnvelope;
use rimz::store::message::{DeliveryGate, MessageRecord};

use super::*;

#[test]
fn handles_include_live_agents_and_broadcast() {
    let mut coder = rimz::testkit::agent_state("codex", "sess-coder", jiff::Timestamp::UNIX_EPOCH);
    coder.role = Some("coder".to_owned());
    let candidates = handles_from_agents(&[coder], jiff::Timestamp::UNIX_EPOCH);
    assert_eq!(values(&candidates), ["@coder", "@all"]);
}

#[test]
fn handles_include_leader_for_live_team_cohorts() {
    let mut forge = lane_agent(Some("feat-a"), "/repo/.worktrees/feat-a");
    forge.agent_id = "sess-a".into();
    forge.team = Some("forge".to_owned());
    forge.role = Some("planner".to_owned());
    let one = values(&handles_from_agents(
        std::slice::from_ref(&forge),
        jiff::Timestamp::UNIX_EPOCH,
    ));
    assert!(one.contains(&"@leader".to_owned()), "{one:?}");

    let mut recon = lane_agent(Some("feat-b"), "/repo/.worktrees/feat-b");
    recon.agent_id = "sess-b".into();
    recon.team = Some("recon".to_owned());
    recon.role = Some("scout".to_owned());
    let two = values(&handles_from_agents(
        &[forge, recon],
        jiff::Timestamp::UNIX_EPOCH,
    ));
    assert!(
        two.contains(&"@leader".to_owned())
            && two.contains(&"@leader#feat-a".to_owned())
            && two.contains(&"@leader#feat-b".to_owned()),
        "{two:?}"
    );
}

fn lane_agent(channel: Option<&str>, worktree_path: &str) -> AgentState {
    let mut agent = AgentState {
        worktree_path: Some(worktree_path.to_owned()),
        ..rimz::testkit::agent_state("claude", "sess", jiff::Timestamp::UNIX_EPOCH)
    };
    if let Some(name) = channel {
        rimz::testkit::set_lane(&mut agent, name);
    }
    agent
}

fn managed_worktree(name: &str, branch: &str) -> rimz::worktree::ManagedWorktree {
    let path = std::path::PathBuf::from(format!("/repo/.worktrees/{name}"));
    rimz::worktree::ManagedWorktree {
        marker: rimz::worktree::WorktreeMarker {
            loop_fire: None,
            external: None,
            version: 1,
            name: name.to_owned(),
            branch: branch.to_owned(),
            base_branch: None,
            from_pr: None,
            base_ref: "main".to_owned(),
            repo_root: "/repo".into(),
            worktree_path: path.clone(),
            created_at: jiff::Timestamp::UNIX_EPOCH,
            pr_head: None,
        },
        path,
        branch: Some(branch.to_owned()),
    }
}

fn lane_fixture() -> (Vec<AgentState>, Vec<rimz::worktree::ManagedWorktree>) {
    let ended = AgentState {
        ended_at: Some(jiff::Timestamp::UNIX_EPOCH),
        ..lane_agent(Some("old"), "/repo")
    };
    let agents = vec![
        lane_agent(Some("design"), "/repo"),
        lane_agent(Some("design"), "/repo"),
        ended,
        lane_agent(Some("feat"), "/repo/.worktrees/feat"),
        lane_agent(None, "/repo"),
        lane_agent(Some("forge/cell"), "/repo"),
        lane_agent(Some("owned"), "/repo"),
        lane_agent(Some("topic/owned"), "/repo"),
    ];
    let worktrees = vec![
        managed_worktree("feat", "feat"),
        managed_worktree("owned", "topic/owned"),
    ];
    (agents, worktrees)
}

fn values(candidates: &[Candidate]) -> Vec<String> {
    candidates
        .iter()
        .map(|candidate| candidate.value.clone())
        .collect()
}

#[test]
fn channel_completion_offers_only_lanes_a_launch_accepts() {
    let (agents, worktrees) = lane_fixture();

    assert_eq!(values(&launch_channels(&agents, &worktrees)), ["design"]);
}

#[test]
fn scope_completion_names_each_lane_once_and_keeps_worktree_branches() {
    let (agents, worktrees) = lane_fixture();

    let candidates = scope_candidates(&agents, &worktrees);

    assert_eq!(
        values(&candidates),
        [
            "feat",
            "owned",
            "design",
            "#design",
            "forge/cell",
            "#forge/cell",
            "topic/owned",
            "#topic/owned",
        ]
    );
    assert_eq!(candidates[1].help.as_deref(), Some("topic/owned"));
}

#[test]
fn mini_completion_does_not_synthesize_suffixes() {
    let config = MachineConfig::default();
    let names = values(&agent_specs_from(&config));
    assert!(names.iter().any(|name| name == "opencode-mini"));
    assert!(!names.iter().any(|name| name.starts_with("opencode-mini-")));
}

#[test]
fn agent_specs_include_configured_names_and_hide_permission_variants() {
    let mut config = MachineConfig::default();
    config.agents.profiles.0.insert(
        "writer".to_owned(),
        toml::from_str(r#"agent = "claude""#).expect("profile fixture"),
    );
    config.agents.teams.0.insert(
        "forge".to_owned(),
        toml::from_str(r#"roles = [{ role = "planner", profile = "writer" }]"#)
            .expect("team fixture"),
    );
    let candidates = agent_specs_from(&config);
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.value == "writer")
    );
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.value == "forge.planner")
    );
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.value == "writer-yolo" && candidate.hidden)
    );
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.value == "writer-auto-approve" && candidate.hidden)
    );
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.value == "claude-auto-approve" && candidate.hidden)
    );
    assert_eq!(team_names_from(&config)[0].value, "forge");
}

#[test]
fn subagent_profiles_resolve_in_the_subagent_namespace() {
    let mut config = MachineConfig::default();
    config.agents.profiles.0.insert(
        "writer".to_owned(),
        toml::from_str(r#"agent = "claude""#).expect("profile fixture"),
    );
    config.subagents.profiles.0.insert(
        "reviewer".to_owned(),
        toml::from_str(r#"agent = "codex""#).expect("profile fixture"),
    );
    config.subagents.profiles.0.insert(
        "land~helper".to_owned(),
        toml::from_str(r#"agent = "codex""#).expect("profile fixture"),
    );
    let candidates = subagent_profiles_from(&config);
    assert!(
        !candidates
            .iter()
            .any(|candidate| candidate.value.contains('~'))
    );

    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.value == "reviewer")
    );
    assert!(
        !candidates
            .iter()
            .any(|candidate| candidate.value == "writer")
    );
}

#[test]
fn subagent_profiles_exclude_commands_while_agent_specs_include_them() {
    let mut config = MachineConfig::default();
    config
        .agents
        .commands
        .0
        .insert("reflect-notes".to_owned(), "rimz notes".to_owned());
    config.subagents.profiles.0.insert(
        "reviewer".to_owned(),
        toml::from_str(r#"agent = "codex""#).expect("profile fixture"),
    );

    let agent_values = values(&agent_specs_from(&config));
    assert!(
        agent_values.iter().any(|name| name == "reflect-notes"),
        "agent specs must include configured commands: {agent_values:?}"
    );

    let subagent_values = values(&subagent_profiles_from(&config));
    assert!(
        subagent_values.iter().any(|name| name == "reviewer"),
        "subagent profiles must include configured subagents: {subagent_values:?}"
    );
    assert!(
        !subagent_values.iter().any(|name| name == "reflect-notes"),
        "subagent profiles must omit [agents.commands]: {subagent_values:?}"
    );
}

#[test]
fn missing_store_has_no_room_candidates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = test_workspace(dir.path());
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state paths");
    let runtime =
        RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime paths");
    assert!(room_context_from(workspace.clone(), paths.clone(), runtime.clone()).is_none());
    let err = CompletionCtx::for_room(workspace, paths, runtime)
        .err()
        .expect("missing store must fail");
    assert!(matches!(err, CompletionErr::NoRoom), "{err:?}");
}

#[test]
fn config_leaf_walk_emits_dotted_keys() {
    let value: toml::Value =
        toml::from_str("[theme.display]\nmax_cols = 3\n").expect("config fixture");
    let mut leaves = Vec::new();
    collect_config_leaves(&value, "", &mut leaves);
    assert_eq!(
        leaves,
        [("theme.display.max_cols".to_owned(), "3".to_owned())]
    );

    let default_value =
        toml::Value::try_from(MachineConfig::default()).expect("serialize default config");
    let mut default_leaves = Vec::new();
    collect_config_leaves(&default_value, "", &mut default_leaves);
    assert!(
        default_leaves
            .iter()
            .any(|(key, val)| key == "palette.prompt_history" && val == "true"),
        "{default_leaves:?}"
    );
}

#[test]
fn config_keys_complete_builtin_and_added_models_and_fields() {
    let default_candidates = config_keys_from(&MachineConfig::default()).expect("default keys");
    let default_keys = values(&default_candidates);
    for expected in [
        "models",
        "models.claude",
        "models.codex",
        "models.antigravity",
        "models.claude.opus",
        "models.claude.opus.id",
        "models.claude.opus.tier",
        "models.claude.opus.effort",
        "models.claude.opus.max-effort",
        "models.codex.sol",
        "models.codex.sol.id",
        "models.codex.sol.tier",
        "models.codex.sol.effort",
        "models.codex.sol.max-effort",
        "models.antigravity.helium",
        "models.antigravity.neon.id",
        "models.antigravity.argon.tier",
        "models.antigravity.gemini-pro-orchestrator-neon.effort",
    ] {
        assert!(
            default_keys.iter().any(|key| key == expected),
            "missing default model completion key {expected:?}"
        );
    }
    let sol_id = default_candidates
        .iter()
        .find(|candidate| candidate.value == "models.codex.sol.id")
        .expect("models.codex.sol.id candidate");
    assert_eq!(
        sol_id.help.as_deref(),
        Some("follows the newest sol"),
        "codex id completion should explain dynamic alias"
    );

    let custom: MachineConfig = toml::from_str(
        r#"
[models.antigravity]
xenon = { id = "gemini-xenon", effort = "high" }

[models.opencode]
"deepseek-v4.1-flash" = { tier = "junior" }
"#,
    )
    .expect("custom config");
    let custom_keys = values(&config_keys_from(&custom).expect("custom keys"));
    for expected in [
        "models.antigravity.xenon",
        "models.antigravity.xenon.id",
        "models.antigravity.xenon.tier",
        "models.antigravity.xenon.effort",
        "models.antigravity.xenon.max-effort",
        "models.opencode",
    ] {
        assert!(
            custom_keys.iter().any(|key| key == expected),
            "missing custom model completion key {expected:?}"
        );
    }
    assert!(
        !custom_keys
            .iter()
            .any(|key| key.starts_with("models.opencode.deepseek-v4.1-flash")),
        "dotted model names cannot be addressed by dotted keys: {custom_keys:?}"
    );
}

#[test]
fn filter_terms_offer_fields_then_enum_values() {
    let values = |current: &str| {
        filter_terms(std::ffi::OsStr::new(current))
            .iter()
            .map(|candidate| candidate.get_value().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    let fields = values("");
    for field in rimz::address::selector::Field::ALL {
        assert!(fields.contains(&field.name().to_owned()), "{fields:?}");
    }
    assert_eq!(values("st"), ["status"]);
    assert_eq!(values("kind=codex er"), ["kind=codex error"]);
    assert_eq!(values("status=idle,ru"), ["status=idle,running"]);
    assert_eq!(values("live!="), ["live!=yes", "live!=no"]);
    assert_eq!(values("error=rate"), ["error=rate-limit"]);
    assert_eq!(values("status=idle\u{a0}st"), ["status=idle\u{a0}status"]);
    assert!(values("ctx>").is_empty());
    assert!(values("bogus=").is_empty());
}

fn test_workspace(root: &std::path::Path) -> ResolvedWorkspace {
    ResolvedWorkspace {
        workspace_id: rimz::WorkspaceId::from_project_root(root),
        project_root: root.to_path_buf(),
        cwd_project_root: None,
        root_class: rimz::workspace::RootClass::Directory,
        worktree_root: root.to_path_buf(),
        worktree_branch: None,
        session_name: "rimz-test".to_owned(),
        mux_hint: None,
    }
}

fn write_test_workspace_record(paths: &StatePaths, workspace: &ResolvedWorkspace) {
    let record = rimz::workspace::record::WorkspaceRecord {
        layout: 2,
        workspace_id: workspace.workspace_id.clone(),
        project_root: workspace.project_root.clone(),
        worktree_root: Some(workspace.worktree_root.clone()),
        session_name: workspace.session_name.clone(),
        root_class: workspace.root_class,
        rimz_bin: None,
        rimz_build: None,
        host_pid_ns: None,
        pins: Default::default(),
        remote_control_off: Default::default(),
        agent_shell: None,
        terminal_path: None,
        skipped: Vec::new(),
        updated_at: jiff::Timestamp::now(),
    };
    rimz::workspace::record::write(paths, &record).expect("write workspace record");
}

fn has_completer(arg: &clap::Arg) -> bool {
    arg.get::<clap_complete::ArgValueCandidates>().is_some()
        || arg.get::<clap_complete::ArgValueCompleter>().is_some()
}

#[test]
fn every_completer_attachment_in_cli_maps_to_a_completer_id_and_back() {
    fn walk<'a>(
        cmd: &'a clap::Command,
        path: &mut Vec<&'a str>,
        attached: &mut BTreeSet<(Vec<String>, String)>,
    ) {
        for arg in cmd.get_arguments() {
            if !has_completer(arg) {
                continue;
            }
            if arg.is_global_set() && !path.is_empty() {
                continue;
            }
            attached.insert((
                path.iter().map(|segment| (*segment).to_owned()).collect(),
                arg.get_id().as_str().to_owned(),
            ));
        }
        for sub in cmd.get_subcommands() {
            if sub.get_name() == "help" {
                continue;
            }
            path.push(sub.get_name());
            walk(sub, path, attached);
            path.pop();
        }
    }

    let root = crate::cli::catalog::raw_cli_command();
    let mut path = Vec::new();
    let mut attached = BTreeSet::new();
    walk(root, &mut path, &mut attached);

    let mut declared = BTreeSet::new();
    for &(entry_path, arg_id, expected_id) in ARG_COMPLETERS {
        let key = (
            entry_path
                .iter()
                .map(|segment| (*segment).to_owned())
                .collect::<Vec<_>>(),
            arg_id.to_owned(),
        );
        assert!(
            declared.insert(key),
            "duplicate ARG_COMPLETERS entry for path={entry_path:?} arg={arg_id:?}"
        );
        assert_eq!(completer_for_arg(entry_path, arg_id), Some(expected_id));
    }
    let missing: Vec<_> = attached.difference(&declared).collect();
    let stale: Vec<_> = declared.difference(&attached).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "ARG_COMPLETERS mismatch: missing={missing:#?}, stale={stale:#?}"
    );
}

#[test]
fn room_scoped_candidates_return_no_room_without_room_context() {
    let ctx = CompletionCtx::default();
    for id in [
        CompleterId::Handles,
        CompleterId::MessageTargets,
        CompleterId::QueuedMessageIds,
        CompleterId::AllMessageIds,
        CompleterId::AgentRefs,
        CompleterId::PaneTargets,
        CompleterId::Worktrees,
        CompleterId::Channels,
        CompleterId::ScopeNames,
        CompleterId::TranscriptTargets,
    ] {
        let err = candidates(id, &ctx).expect_err("expected NoRoom");
        assert!(matches!(err, CompletionErr::NoRoom), "{id:?}: {err:?}");
    }
}

#[test]
fn candidates_over_injectable_room_context_read_store_and_snapshot() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = test_workspace(dir.path());
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state paths");
    let runtime =
        RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime.clone()).expect("open store");
    write_test_workspace_record(&paths, &workspace);

    let mut observation =
        AgentLifecycleObservation::new(Some("sess-coder".into()), LifecycleSignal::Registered);
    observation.launch.role = Some("coder".to_owned());
    observation.worktree_path = Some(dir.path().display().to_string());
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            "rimz-test",
            "codex",
            "SessionStart",
            &observation,
        ))
        .expect("append lifecycle");

    let snapshot = store.snapshot_cached().expect("snapshot");
    let agent = snapshot.agents.first().expect("seeded agent");
    let message = MessageRecord::new(
        workspace.workspace_id.clone(),
        agent,
        "verify catalog completion".to_owned(),
        DeliveryGate::Done,
    );
    let message_id = message.message_id.to_string();
    store
        .queue_message(&message, "rimz-test")
        .expect("queue message");

    let ctx = CompletionCtx::for_room(workspace, paths, runtime).expect("for_room");

    let handles = values(&candidates(CompleterId::Handles, &ctx).expect("handles"));
    assert_eq!(handles, ["@coder", "@all"]);

    let targets = values(&candidates(CompleterId::MessageTargets, &ctx).expect("message targets"));
    assert_eq!(targets, ["@coder", "@all"]);

    let refs = values(&candidates(CompleterId::AgentRefs, &ctx).expect("agent refs"));
    assert!(refs.contains(&"@coder".to_owned()), "{refs:?}");

    let queued = values(&candidates(CompleterId::QueuedMessageIds, &ctx).expect("queued"));
    assert_eq!(queued, [message_id.as_str()]);

    let all_ids = values(&candidates(CompleterId::AllMessageIds, &ctx).expect("all ids"));
    assert_eq!(all_ids, [message_id.as_str()]);

    let panes = values(&candidates(CompleterId::PaneTargets, &ctx).expect("panes"));
    assert!(panes.contains(&"sidebar".to_owned()), "{panes:?}");
    assert!(panes.contains(&"@coder".to_owned()), "{panes:?}");

    let transcript =
        values(&candidates(CompleterId::TranscriptTargets, &ctx).expect("transcript targets"));
    assert!(transcript.contains(&"@coder".to_owned()), "{transcript:?}");
}

#[test]
fn for_room_and_candidates_surface_store_errors_instead_of_swallowing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = test_workspace(dir.path());
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state paths");
    let runtime =
        RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime paths");
    let _store = Store::open(paths.clone(), runtime.clone()).expect("open store");
    std::fs::write(&paths.workspace_record, "{not-valid-json\n").expect("corrupt workspace record");

    assert!(room_context_from(workspace.clone(), paths.clone(), runtime.clone()).is_none());
    let err = CompletionCtx::for_room(workspace.clone(), paths.clone(), runtime.clone())
        .err()
        .expect("corrupt workspace record must fail");
    assert!(matches!(err, CompletionErr::Failed(_)), "{err:?}");

    write_test_workspace_record(&paths, &workspace);
    let ctx = CompletionCtx::for_room(workspace, paths.clone(), runtime).expect("for_room");
    std::fs::create_dir_all(paths.messages_dir.join("messages.jsonl"))
        .expect("replace queue file with directory");
    let err = candidates(CompleterId::QueuedMessageIds, &ctx)
        .expect_err("unreadable queue file must fail");
    assert!(matches!(err, CompletionErr::Failed(_)), "{err:?}");
}

#[test]
fn candidates_cover_machine_config_filters_mux_and_marks() {
    let mut config = MachineConfig::default();
    config.agents.profiles.0.insert(
        "writer".to_owned(),
        toml::from_str(r#"agent = "claude""#).expect("profile fixture"),
    );
    config.agents.teams.0.insert(
        "forge".to_owned(),
        toml::from_str(r#"roles = [{ role = "planner", profile = "writer" }]"#)
            .expect("team fixture"),
    );
    config.subagents.profiles.0.insert(
        "reviewer".to_owned(),
        toml::from_str(r#"agent = "codex""#).expect("subagent fixture"),
    );
    let ctx = CompletionCtx::default()
        .with_machine(Arc::new(config))
        .with_current("status=idle,ru");

    let specs = values(&candidates(CompleterId::AgentSpecs, &ctx).expect("agent specs"));
    assert!(specs.contains(&"writer".to_owned()), "{specs:?}");

    let subagents =
        values(&candidates(CompleterId::SubagentProfiles, &ctx).expect("subagent profiles"));
    assert!(subagents.contains(&"reviewer".to_owned()), "{subagents:?}");

    let teams = values(&candidates(CompleterId::TeamNames, &ctx).expect("team names"));
    assert!(teams.contains(&"forge".to_owned()), "{teams:?}");

    let keys = values(&candidates(CompleterId::ConfigKeys, &ctx).expect("config keys"));
    assert!(
        keys.contains(&"palette.prompt_history".to_owned()),
        "{keys:?}"
    );

    let filters = values(&candidates(CompleterId::FilterTerms, &ctx).expect("filter terms"));
    assert_eq!(filters, ["status=idle,running"]);

    let muxes = values(&candidates(CompleterId::MuxNames, &ctx).expect("mux names"));
    assert_eq!(muxes, ["zellij", "tmux"]);

    let marks = values(&candidates(CompleterId::Marks, &ctx).expect("marks"));
    assert_eq!(marks, ["read", "unread", "alert"]);
}

#[test]
fn channels_and_scope_names_succeed_in_non_git_directory_room() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = test_workspace(dir.path());
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state paths");
    let runtime =
        RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime.clone()).expect("open store");
    write_test_workspace_record(&paths, &workspace);

    let mut observation =
        AgentLifecycleObservation::new(Some("sess-design".into()), LifecycleSignal::Registered);
    observation.launch.role = Some("coder".to_owned());
    observation.launch.channel = Some("design".to_owned());
    observation.launch.lane =
        Some(rimz::worktree::own_lane(dir.path(), dir.path()).adopt(Some("design")));
    observation.worktree_path = Some(dir.path().display().to_string());
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            "rimz-test",
            "codex",
            "SessionStart",
            &observation,
        ))
        .expect("append lifecycle");

    let ctx = CompletionCtx::for_room(workspace, paths, runtime).expect("for_room");

    let channels = values(&candidates(CompleterId::Channels, &ctx).expect("channels in non-repo"));
    assert_eq!(channels, ["design"]);

    let scopes = values(&candidates(CompleterId::ScopeNames, &ctx).expect("scopes in non-repo"));
    assert_eq!(scopes, ["design", "#design"]);

    let wt_err = candidates(CompleterId::Worktrees, &ctx).expect_err("worktrees needs git repo");
    assert!(matches!(wt_err, CompletionErr::Failed(_)), "{wt_err:?}");

    let broken_repo = tempfile::tempdir().expect("broken repo tempdir");
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(broken_repo.path())
        .status()
        .expect("git init");
    assert!(init.success());
    std::fs::write(
        broken_repo.path().join(".git/rimz-worktree.json"),
        "{corrupt",
    )
    .expect("corrupt marker");
    let mut broken_ctx = ctx;
    broken_ctx
        .room
        .as_mut()
        .expect("room")
        .workspace
        .project_root = broken_repo.path().to_path_buf();
    assert!(matches!(
        candidates(CompleterId::Channels, &broken_ctx),
        Err(CompletionErr::Failed(_))
    ));
    assert!(matches!(
        candidates(CompleterId::ScopeNames, &broken_ctx),
        Err(CompletionErr::Failed(_))
    ));
}

#[test]
fn completion_err_failed_formats_transparently_without_doubling() {
    let simple = CompletionErr::Failed(anyhow::anyhow!("boom"));
    assert_eq!(format!("{simple}"), "boom");
    assert_eq!(format!("{simple:#}"), "boom");

    let chained = CompletionErr::Failed(anyhow::anyhow!("disk full").context("reading history"));
    assert_eq!(format!("{chained}"), "reading history");
    assert_eq!(format!("{chained:#}"), "reading history: disk full");
}

#[test]
fn shell_all_message_ids_and_agent_refs_tolerate_one_unreadable_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = test_workspace(dir.path());
    let paths = StatePaths::under(workspace.workspace_id.clone(), dir.path()).expect("state paths");
    let runtime =
        RuntimePaths::under(workspace.workspace_id.clone(), dir.path()).expect("runtime paths");
    let store = Store::open(paths.clone(), runtime.clone()).expect("open store");
    write_test_workspace_record(&paths, &workspace);

    let mut observation =
        AgentLifecycleObservation::new(Some("sess-coder".into()), LifecycleSignal::Registered);
    observation.launch.role = Some("coder".to_owned());
    observation.worktree_path = Some(dir.path().display().to_string());
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            "rimz-test",
            "codex",
            "SessionStart",
            &observation,
        ))
        .expect("append lifecycle");

    let snapshot = store.snapshot_cached().expect("snapshot");
    let agent = snapshot.agents.first().expect("seeded agent");
    let message = MessageRecord::new(
        workspace.workspace_id.clone(),
        agent,
        "keep live message when history fails".to_owned(),
        DeliveryGate::Done,
    );
    let message_id = message.message_id.to_string();
    store
        .queue_message(&message, "rimz-test")
        .expect("queue message");

    if paths.message_history_dir.exists() {
        std::fs::remove_dir_all(&paths.message_history_dir).expect("remove history dir");
    }
    if let Some(parent) = paths.message_history_dir.parent() {
        std::fs::create_dir_all(parent).expect("create history parent");
    }
    std::fs::write(&paths.message_history_dir, "not a directory").expect("block history dir");

    if paths.runs_dir.exists() {
        std::fs::remove_dir_all(&paths.runs_dir).expect("remove runs dir");
    }
    if let Some(parent) = paths.runs_dir.parent() {
        std::fs::create_dir_all(parent).expect("create runs parent");
    }
    std::fs::write(&paths.runs_dir, "not a directory").expect("block runs dir");

    let ctx = CompletionCtx::for_room(workspace, paths, runtime).expect("for_room");
    let room = ctx.room.as_ref().expect("room context");

    assert!(matches!(
        candidates(CompleterId::AllMessageIds, &ctx),
        Err(CompletionErr::Failed(_))
    ));
    assert_eq!(
        values(&all_message_ids_from(room, true).unwrap()),
        [message_id.as_str()]
    );

    assert!(matches!(
        candidates(CompleterId::AgentRefs, &ctx),
        Err(CompletionErr::Failed(_))
    ));
    let shell_refs = values(&agent_refs_from(room, true).unwrap());
    assert!(shell_refs.contains(&"@coder".to_owned()), "{shell_refs:?}");
}
