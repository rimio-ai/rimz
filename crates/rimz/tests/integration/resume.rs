//! Resume-on-rebirth, driven through the REAL fold.
//!
//! The bug these tests guard against: `plan_resume` reads the durable audit
//! rollup, but the rollup builds each agent's pane via `PaneRef::from_id`, which
//! leaves `session_name` empty. A prior filter compared that empty stamp against
//! the live session name and so dropped every candidate, on every rebirth, for
//! every workspace — the reborn room always came up bare.
//!
//! The load-bearing property here is that the `PaneRef` comes from the production
//! reducer (append real lifecycle events → `runtime_projection(Audit)`), not a
//! hand-built test value. The in-module unit tests in `src/harness/resume.rs` cannot
//! catch a rollup-shape mismatch because they fabricate the `AgentState`; these
//! do, because the fold produces it.

use rimz::EventEnvelope;
use rimz::agents::lifecycle::LifecycleSignal;
use rimz::agents::{AgentLifecycleObservation, LaunchParams};
use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};
use rimz::ids::AgentKind;
use rimz::ids::MuxName;
use rimz::ids::PaneId;
use std::path::Path;

use crate::common::Harness;

/// A `Registered` observation for a root agent that stamped a pane in a worktree
/// — the shape a `SessionStart` hook records. `name` is the durable card name a
/// launcher passes through; pinning it keeps the resume argv deterministic.
fn registered(
    agent_id: &str,
    name: &str,
    pane_raw: &str,
    worktree: &str,
    branch: &str,
) -> AgentLifecycleObservation {
    AgentLifecycleObservation {
        launch_id: None,
        on_screen: None,
        state_snapshot: None,
        ask_queue: None,
        agent_id: Some(agent_id.into()),
        agent_name: Some(name.to_owned()),
        launch: LaunchParams::default(),
        signal: LifecycleSignal::Registered,
        end_reason: None,
        subagent_outcome: None,
        agent_pid: None,
        account_key: None,
        agent_process_start: None,
        runtime_owner: None,
        worktree_path: Some(worktree.to_owned()),
        worktree_branch: Some(branch.to_owned()),
        task: None,
        prompt: None,
        description: None,
        transcript_path: None,
        origin: None,
        compacted_from: None,
        retired_context_tokens: None,
        compaction_evidence: None,
        usage: rimz::agents::AgentUsageSummary::default(),
        pane_id: Some(PaneId::from_parts(MuxName::Zellij, pane_raw)),
        pane_stamp: None,
        parent_agent_id: None,
        background_shells: None,
        background_scripts: None,
        script_ask: false,
    }
}

/// Plan a resume from the workspace's real audit rollup, the way `plan_room_resume`
/// does, so the `AgentState` under test is whatever the fold actually produces.
fn plan_from_rollup(h: &Harness) -> rimz::harness::resume::ResumePlan {
    plan_from_rollup_with_profiles(h, &rimz::config::ProfilesConfig::default())
}

fn plan_from_rollup_with_profiles(
    h: &Harness,
    profiles: &rimz::config::ProfilesConfig,
) -> rimz::harness::resume::ResumePlan {
    let projection = h
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("audit projection");
    rimz::harness::resume::plan_resume(
        &projection.agents,
        &projection.ended,
        rimz::harness::resume::ResumeContext {
            in_place: false,
            project_root: None,
            workspace_id: &h.workspace_id,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: h.store.runtime_paths(),
            profiles,
            subagent_profiles: &rimz::config::ProfilesConfig::default(),
            selection: &rimz::config::Selection::default(),
            max: rimz::config::ResumeConfig::default().max,
            accounts: &rimz::config::AccountsConfig::default(),
        },
        |_| true,
        |_| true,
    )
}

#[test]
fn recordless_resume_attach_preserves_mode_and_profile_replay() {
    use rimz::agents::PermissionMode::Auto;
    let h = Harness::new();
    let mut observation = registered("saved", "worker", "terminal_2", "/repo", "main");
    observation.launch.profile = Some("worker".to_owned());
    observation.launch.mode = Some(Auto);
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &observation))
        .unwrap();
    h.store
        .attach_agent_pane(
            &AgentKind::new_unchecked("claude"),
            &"saved".into(),
            Some(&"saved".into()),
            &Default::default(),
            "rimz-test",
            &PaneId::from_parts(MuxName::Zellij, "terminal_3"),
            rimz::store::runtime::current_process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                "saved",
            ),
            None,
            None,
            Some(&LaunchParams::default()),
        )
        .unwrap();
    let projection = h
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let row = projection.agents.first().unwrap();
    assert_eq!(row.mode, Some(Auto));
    assert!(row.record.is_none());
    let profiles = serde_json::from_value(serde_json::json!({
        "worker": {"agent": "claude", "model": "sonnet", "fast": true}
    }))
    .unwrap();
    let posture = rimz::harness::resume::resolve_posture_under(
        rimz::harness::resume::PostureRequest {
            record: row.record.as_deref(),
            profile: row.profile.as_deref(),
            kind: &row.kind,
            stamped_mode: row.mode,
            stamped_tier: row.tier.as_deref(),
            stamped_middleware: row.middleware.as_deref(),
            stamped_labels: Some(&row.labels),
        },
        &profiles,
        None,
        &rimz::config::Selection::default(),
    );
    assert!(posture.degraded.is_none());
    assert_eq!(posture.launch.model.as_deref(), Some("sonnet"));
    assert_eq!(posture.launch.fast, Some(true));
    let settings = posture
        .launch
        .args
        .windows(2)
        .find(|pair| pair[0] == "--settings")
        .unwrap();
    let settings: serde_json::Value = serde_json::from_str(&settings[1]).unwrap();
    assert_eq!(settings["fastMode"], true);
}

#[test]
fn bare_fallback_wrapper_attach_preserves_recorded_code_mode_across_resumes() {
    let h = Harness::new();
    let project_root = tempfile::tempdir().unwrap();
    let mut observation = registered(
        "saved-cm",
        "triager",
        "terminal_2",
        &project_root.path().display().to_string(),
        "main",
    );
    observation.launch.profile = Some("triager".to_owned());
    observation.launch.isolation = Some(rimz::config::Isolation::Host);
    observation.launch.record = Some(Box::new(rimz::agents::LaunchRecord {
        model: Some("opus".to_owned()),
        code_mode: Some(true),
        ..Default::default()
    }));
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &observation))
        .unwrap();

    // First resume: profile `triager` is missing so plan_resume degrades to bare.
    let first_plan = plan_from_rollup(&h);
    assert_eq!(first_plan.tabs.len(), 1, "{first_plan:?}");
    let first_argv = &single_column(&first_plan.tabs[0])[0];
    let payload_path = first_argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .expect("exec request path");
    let payload = std::fs::read_to_string(payload_path).expect("exec request contents");
    let worktree = first_argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--worktree-path").then(|| Path::new(&pair[1])));
    let envelope = rimz::harness::launch::decode_exec_envelope("claude", worktree, &payload)
        .expect("decode exec envelope");

    // Run the real exec wrapper planner (resolve_model + compile), not a direct attach bypass.
    let machine = rimz::config::MachineConfig::default();
    let initial_agents = h
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap()
        .agents;
    let initial_audit = h.store.audit_rows().unwrap();
    let prepared = rimz::harness::launch_plan::prepare_exec(
        envelope,
        project_root.path(),
        project_root.path(),
        Path::new("/bin/rimz"),
        &machine,
        None,
        &|| Ok(initial_agents.clone()),
        &|| Ok(initial_audit.clone()),
        |_, _| Ok(None),
        None,
    );
    let (plan, _) = prepared
        .outcome
        .expect("wrapper prepare_exec succeeds on bare fallback");
    assert_eq!(
        (
            plan.request.identity.params.code_mode,
            plan.request
                .identity
                .params
                .record
                .as_deref()
                .and_then(|r| r.code_mode),
            plan.process()
                .env
                .get("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE")
                .map(String::as_str),
        ),
        (Some(true), Some(true), Some("1")),
        "first bare fallback must compile with code mode and keep it on the wrapper record"
    );

    // Wrapper attaches the pane with its resolved params (which overwrites state.record on fold).
    h.store
        .attach_agent_pane(
            &AgentKind::new_unchecked("claude"),
            &"saved-cm".into(),
            Some(&"saved-cm".into()),
            &Default::default(),
            "rimz-test",
            &PaneId::from_parts(MuxName::Zellij, "terminal_3"),
            rimz::store::runtime::current_process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                "saved-cm",
            ),
            plan.request.identity.params.isolation,
            Some(rimz::config::Isolation::Host),
            Some(&plan.request.identity.params),
        )
        .unwrap();

    // Folded state keeps code_mode, and a second bare-fallback resume resolves it again.
    let projection = h
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let row = projection.agents.first().unwrap();
    assert_eq!(
        row.record.as_deref().and_then(|r| r.code_mode),
        Some(true),
        "folded record after wrapper attach must keep code_mode: {:?}",
        row.record
    );
    let second_posture = rimz::harness::resume::resolve_posture_under(
        rimz::harness::resume::PostureRequest {
            record: row.record.as_deref(),
            profile: row.profile.as_deref(),
            kind: &row.kind,
            stamped_mode: row.mode,
            stamped_tier: row.tier.as_deref(),
            stamped_middleware: row.middleware.as_deref(),
            stamped_labels: Some(&row.labels),
        },
        &rimz::config::ProfilesConfig::default(),
        None,
        &rimz::config::Selection::default(),
    );
    assert!(second_posture.degraded.is_some());
    assert_eq!(
        (
            second_posture.launch.code_mode,
            second_posture
                .launch
                .record
                .as_deref()
                .and_then(|r| r.code_mode),
        ),
        (Some(true), Some(true))
    );
}

#[test]
fn keyless_record_stays_keyless_across_wrapper_attach_and_profile_revert() {
    let profiles_with = |code_mode: bool| {
        let mut map = std::collections::BTreeMap::new();
        map.insert(
            "triager".to_owned(),
            toml::from_str(&format!("agent = \"claude\"\ncode-mode = {code_mode}")).unwrap(),
        );
        rimz::config::ProfilesConfig::from(map)
    };
    let profiles_off = profiles_with(false);
    let profiles_on = profiles_with(true);

    for (case, initial_record) in [
        (
            "keyless_record",
            Some(Box::new(rimz::agents::LaunchRecord {
                model: Some("opus".to_owned()),
                code_mode: None,
                ..Default::default()
            })),
        ),
        ("no_record", None),
    ] {
        let h = Harness::new();
        let project_root = tempfile::tempdir().unwrap();
        let mut observation = registered(
            "legacy-cm",
            "triager",
            "terminal_2",
            &project_root.path().display().to_string(),
            "main",
        );
        observation.launch.profile = Some("triager".to_owned());
        observation.launch.isolation = Some(rimz::config::Isolation::Host);
        observation.launch.record = initial_record;
        h.store
            .append_event(&lifecycle(&h, "claude", "SessionStart", &observation))
            .unwrap();

        // Resume once while the profile says code-mode: off through the real wrapper path.
        let plan_off = plan_from_rollup_with_profiles(&h, &profiles_off);
        assert_eq!(plan_off.tabs.len(), 1, "{case}: {plan_off:?}");
        let argv = &single_column(&plan_off.tabs[0])[0];
        let payload_path = argv
            .windows(2)
            .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
            .expect("exec request path");
        let payload = std::fs::read_to_string(payload_path).expect("exec request contents");
        let worktree = argv
            .windows(2)
            .find_map(|pair| (pair[0] == "--worktree-path").then(|| Path::new(&pair[1])));
        let envelope = rimz::harness::launch::decode_exec_envelope("claude", worktree, &payload)
            .expect("decode exec envelope");

        let machine = rimz::config::MachineConfig::default();
        let initial_agents = h
            .store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents;
        let initial_audit = h.store.audit_rows().unwrap();
        let prepared = rimz::harness::launch_plan::prepare_exec(
            envelope,
            project_root.path(),
            project_root.path(),
            Path::new("/bin/rimz"),
            &machine,
            None,
            &|| Ok(initial_agents.clone()),
            &|| Ok(initial_audit.clone()),
            |_, _| Ok(None),
            None,
        );
        let (plan, _) = prepared.outcome.expect("wrapper prepare_exec succeeds");
        assert_eq!(
            (
                plan.request.identity.params.code_mode,
                plan.request
                    .identity
                    .params
                    .record
                    .as_deref()
                    .and_then(|r| r.code_mode),
                plan.process()
                    .env
                    .get("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE")
                    .map(String::as_str),
            ),
            (Some(false), None, Some("0")),
            "{case}: resuming a keyless session under an off profile must run off without pinning code_mode"
        );

        // Wrapper attaches the pane with its resolved params and folds the event log.
        h.store
            .attach_agent_pane(
                &AgentKind::new_unchecked("claude"),
                &"legacy-cm".into(),
                Some(&"legacy-cm".into()),
                &Default::default(),
                "rimz-test",
                &PaneId::from_parts(MuxName::Zellij, "terminal_3"),
                rimz::store::runtime::current_process_owner(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    "legacy-cm",
                ),
                plan.request.identity.params.isolation,
                Some(rimz::config::Isolation::Host),
                Some(&plan.request.identity.params),
            )
            .unwrap();

        let projection = h
            .store
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap();
        let row = projection.agents.first().unwrap();
        assert_eq!(
            row.record.as_deref().and_then(|r| r.code_mode),
            None,
            "{case}: folded record after wrapper attach must stay keyless: {:?}",
            row.record
        );

        // Restoring the profile to on recovers the session and still keeps the record keyless.
        let reverted = rimz::harness::resume::resolve_posture_under(
            rimz::harness::resume::PostureRequest {
                record: row.record.as_deref(),
                profile: row.profile.as_deref(),
                kind: &row.kind,
                stamped_mode: row.mode,
                stamped_tier: row.tier.as_deref(),
                stamped_middleware: row.middleware.as_deref(),
                stamped_labels: Some(&row.labels),
            },
            &profiles_on,
            None,
            &rimz::config::Selection::default(),
        );
        assert!(
            reverted.degraded.is_none(),
            "{case}: {:?}",
            reverted.degraded
        );
        assert_eq!(
            (
                reverted.launch.code_mode,
                reverted.launch.record.as_deref().and_then(|r| r.code_mode),
            ),
            (Some(true), None),
            "{case}: restoring the profile to on must resolve on while keeping record keyless"
        );
    }
}

#[test]
fn empty_dir_missing_cwd_is_still_resumable_on_rebirth() {
    let h = Harness::new();
    let mut observation = registered(
        "empty-session",
        "researcher",
        "terminal_2",
        "/missing/empty/researcher",
        "main",
    );
    observation.launch.checkout = Some("/repo".into());
    h.store
        .append_event(&EventEnvelope::agent_lifecycle(
            h.workspace_id.clone(),
            "room",
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let projection = h
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let plan = rimz::harness::resume::plan_resume(
        &projection.agents,
        &projection.ended,
        rimz::harness::resume::ResumeContext {
            in_place: false,
            project_root: Some(Path::new("/repo")),
            workspace_id: &h.workspace_id,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: h.store.runtime_paths(),
            profiles: &rimz::config::ProfilesConfig::default(),
            subagent_profiles: &rimz::config::ProfilesConfig::default(),
            selection: &rimz::config::Selection::default(),
            max: 10,
            accounts: &rimz::config::AccountsConfig::default(),
        },
        |_| false,
        |_| true,
    );
    assert_eq!(
        plan.tabs.len(),
        1,
        "missing empty-dir cwd must be recreated, not retired"
    );
    assert!(plan.agents_to_end.is_empty());
    assert_eq!(plan.tabs[0].cwd, Path::new("/repo"));
    let request = decode_exec_request(&single_column(&plan.tabs[0])[0]);
    assert_eq!(
        request.worktree_path.as_deref(),
        Some(Path::new("/missing/empty/researcher"))
    );
}

#[test]
fn request_write_failure_skips_resume_without_warnings_or_launch_facts() {
    let h = Harness::new();
    let mut observation = registered("saved", "otter", "terminal_2", "/repo", "main");
    observation.launch.profile = Some("removed-profile".to_owned());
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &observation))
        .unwrap();
    let projection = h
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .unwrap();
    let prompt_dir = h.store.runtime_paths().prompt_dir();
    std::fs::create_dir_all(prompt_dir.parent().unwrap()).unwrap();
    std::fs::write(&prompt_dir, "not a directory").unwrap();
    let result = std::panic::catch_unwind(|| {
        rimz::harness::resume::plan_recorded_resume(
            &projection.agents[0],
            rimz::harness::resume::ResumeContext {
                in_place: false,
                project_root: None,
                workspace_id: &h.workspace_id,
                rimz_bin: Path::new("/bin/rimz"),
                runtime: h.store.runtime_paths(),
                profiles: &rimz::config::ProfilesConfig::default(),
                subagent_profiles: &rimz::config::ProfilesConfig::default(),
                selection: &rimz::config::Selection::default(),
                max: 10,
                accounts: &rimz::config::AccountsConfig::default(),
            },
            &rimz::harness::resume::SingleResumeOptions::default(),
            |_| true,
            |_| true,
        )
    });
    assert!(result.is_ok(), "an artifact write failure must not panic");
    let (plan, facts) = result.unwrap();
    assert!(plan.tabs.is_empty());
    assert!(plan.resumed.is_empty());
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    assert!(facts.is_none());
    assert_eq!(plan.skipped.len(), 1);
    let reason = plan.skipped[0].reason.label();
    assert!(reason.contains("exec request unavailable"), "{reason}");
    assert!(reason.contains(prompt_dir.to_str().unwrap()), "{reason}");
}

#[test]
fn request_write_failure_does_not_stop_other_resume_candidates() {
    let h = Harness::new();
    for (id, pane) in [("blocked", "terminal_2"), ("ready", "terminal_3")] {
        let observation = registered(id, id, pane, "/repo", "main");
        h.store
            .append_event(&lifecycle(&h, "claude", "SessionStart", &observation))
            .unwrap();
    }
    let initial = plan_from_rollup(&h);
    let argv = initial
        .tabs
        .iter()
        .flat_map(single_column)
        .find(|argv| decode_exec_request(argv).identity.name.as_deref() == Some("blocked"))
        .unwrap();
    let request_path = Path::new(argv.last().unwrap());
    std::fs::remove_file(request_path).unwrap();
    std::fs::create_dir(request_path).unwrap();
    let result = std::panic::catch_unwind(|| plan_from_rollup(&h));
    assert!(
        result.is_ok(),
        "one failed candidate must not abort the plan"
    );
    let plan = result.unwrap();
    assert_eq!(plan.resumed.len(), 1);
    assert!(plan.resumed.iter().any(|(_, id)| id.as_str() == "ready"));
    assert_eq!(single_column(&plan.tabs[0]).len(), 1);
    assert_eq!(plan.skipped.len(), 1);
    let reason = plan.skipped[0].reason.label();
    assert!(reason.contains(request_path.to_str().unwrap()), "{reason}");
}

fn resume_argv(h: &Harness, kind: &str, id: &str, name: &str) -> Vec<String> {
    rimz::harness::launch::exec_argv(
        Path::new("/bin/rimz"),
        h.store.runtime_paths(),
        &ExecRequest {
            result_file: None,
            isolation_default: None,
            kind: AgentKind::new_unchecked(kind),
            action: ExecAction::Resume {
                session_id: id.to_owned(),
                extra_args: rimz::agents::spec_by_kind(kind)
                    .unwrap()
                    .launch
                    .permission_args(rimz::agents::PermissionMode::Auto),
            },
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            team_prompt: None,
            machine_teams: false,
            skills: None,
            seat_consensus_skill: false,
            mcps: None,
            no_skill_tool: false,
            allowed_tools: None,
            tools: None,
            provider_account: ProviderAccountState::Unbound,
            run_id: None,
            worktree_path: None,
            close_pane_on_exit: true,
            exit_on_run_completion: false,
            subagent: false,
            continue_session: false,
            no_continue: false,
            follow_up_message: None,
            reminder_section: None,
            identity: ExecIdentity {
                name: Some(name.to_owned()),
                launch_id: Some(id.to_owned()),
                params: LaunchParams {
                    mode: Some(rimz::agents::PermissionMode::Auto),
                    ..Default::default()
                },
                ..ExecIdentity::default()
            },
            rimz_capabilities: None,
            hibernate_wake: None,
            discarded_legacy_agent: None,
            degraded_to_bare: false,
        },
    )
    .expect("resume argv")
}

fn decode_exec_request(argv: &[String]) -> ExecRequest {
    let payload = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .expect("exec request path");
    let payload = std::fs::read_to_string(payload).expect("exec request contents");
    let worktree = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--worktree-path").then(|| Path::new(&pair[1])));
    let kind = &argv
        .windows(3)
        .find(|words| words[0] == "agents" && words[1] == "exec")
        .expect("exec wrapper")[2];
    rimz::harness::launch::decode_exec_request(kind, worktree, &payload)
        .expect("decode exec request")
}

fn single_column(tab: &rimz::mux::ResumeTab) -> Vec<Vec<String>> {
    tab.layout
        .columns
        .first()
        .expect("resume tab has one column")
        .panes
        .iter()
        .map(|pane| pane.argv.clone())
        .collect()
}

fn lifecycle(
    h: &Harness,
    kind: &str,
    event: &str,
    obs: &AgentLifecycleObservation,
) -> EventEnvelope {
    EventEnvelope::agent_lifecycle(h.workspace_id.clone(), "rimz-test", kind, event, obs)
}

#[cfg(unix)]
mod agent_ref {
    use super::*;
    use crate::common::room::seed_live_zellij_room;
    use crate::common::{
        CommandTimeoutExt, Env, path_with_front, resumed_pane, trust_codex_hooks,
        trust_codex_projects_at, write_definition, write_env_dump_shim, write_fake_login_shell,
        zellij_trace_shim,
    };
    use rimz::agents::PermissionMode;
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState};
    use std::path::PathBuf;
    use std::process::{Command, Output};

    const SESSION: &str = "saved-session";
    const NAME: &str = "bright-otter";
    const UUID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

    /// The materialized room with the saved agent's provider running in its
    /// work pane, the program that lets the lookup answer that pane.
    fn room_panes(kind: &str) -> String {
        let mut panes: Vec<serde_json::Value> =
            serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap();
        panes[1]["pane_command"] = kind.into();
        serde_json::to_string(&panes).unwrap()
    }

    struct Fixture {
        env: Env,
        cwd: PathBuf,
        transcript: PathBuf,
        trace: PathBuf,
        shim: PathBuf,
        shell: PathBuf,
        kind: String,
    }

    impl Fixture {
        fn new(launch: LaunchParams, live: bool, parent: Option<&str>) -> Self {
            let env = Env::new();
            let cwd = env.project_root.join("checkout");
            Self::at_cwd(env, cwd, launch, live, parent, "claude")
        }

        fn at_cwd(
            env: Env,
            cwd: PathBuf,
            launch: LaunchParams,
            live: bool,
            parent: Option<&str>,
            kind: &str,
        ) -> Self {
            env.install_agent_hooks(kind);
            std::fs::write(
                env.rimz_home().join("config.toml"),
                "[agents]\nisolation = 'host'\n",
            )
            .unwrap();
            let model_line = if kind == "codex" {
                ""
            } else {
                "model: sonnet\n"
            };
            write_definition(
                &env,
                "agents",
                "worker",
                &format!("description: Worker\nharness: {kind}\nmode: ask\n{model_line}tools: []"),
                "Work.",
            );
            let shim = write_env_dump_shim(&env, kind);
            let shell = write_fake_login_shell(&env, "resume-shell", &[]);
            std::fs::create_dir_all(&cwd).unwrap();
            let transcript = cwd.join("saved.jsonl");
            std::fs::write(&transcript, "{}\n").unwrap();
            let trace = env.home_root.join("resume-mux.log");
            let workspace = env.resolve_workspace(&env.project_root);
            let store = env.store();
            store.record_workspace(&workspace).unwrap();
            let owner = live.then(|| {
                rimz::store::runtime::current_process_owner(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    SESSION,
                )
            });
            store
                .append_event(&EventEnvelope::agent_launched(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    &AgentKind::new_unchecked(kind),
                    AgentLaunchPayload {
                        system_prompt_digest: None,
                        agent_id: SESSION.into(),
                        launch_id: Some("saved-launch".into()),
                        agent_name: NAME.into(),
                        agent_name_explicit: true,
                        launch: LaunchParams {
                            profile: launch.profile.or_else(|| Some("worker".into())),
                            lane: launch.lane.or_else(|| {
                                Some(crate::common::wait::stamped_lane(
                                    &env,
                                    &cwd,
                                    launch.channel.as_deref().unwrap_or("saved"),
                                ))
                            }),
                            channel: None,
                            mode: launch.mode.or(Some(PermissionMode::Auto)),
                            isolation: launch.isolation.or(Some(rimz::config::Isolation::Host)),
                            record: launch.record.or_else(|| {
                                Some(rimz::agents::LaunchRecord::replay_or_new(
                                    None,
                                    (kind != "codex").then_some("sonnet"),
                                    None,
                                    None,
                                ))
                            }),
                            parent_agent_id: parent.map(Into::into),
                            ..launch
                        },
                        state: AgentLaunchState::Bound,
                        run_id: None,
                        pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_2")),
                        runtime_owner: owner.clone(),
                        worktree_path: Some(cwd.display().to_string()),
                        worktree_branch: None,
                        prompt: None,
                        description: None,
                    },
                ))
                .unwrap();
            let mut observation = AgentLifecycleObservation::new(
                Some(SESSION.into()),
                if live {
                    LifecycleSignal::Registered
                } else {
                    LifecycleSignal::Ended
                },
            );
            observation.runtime_owner = owner;
            observation.transcript_path = Some(transcript.display().to_string());
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    kind,
                    "SessionEnd",
                    &observation,
                ))
                .unwrap();
            seed_live_zellij_room(
                &env.runtime_paths(),
                &workspace.session_name,
                serde_json::from_str(&room_panes(kind)).unwrap(),
            );
            std::fs::write(env.home_root.join("presence.wasm"), b"test-presence").unwrap();
            Self {
                env,
                cwd,
                transcript,
                trace,
                shim,
                shell,
                kind: kind.to_owned(),
            }
        }

        fn command(&self, reference: &str) -> Command {
            self.command_args(&["resume", reference])
        }

        fn command_args(&self, args: &[&str]) -> Command {
            self.subcommand_args("agents", args)
        }

        fn teams_args(&self, args: &[&str]) -> Command {
            self.subcommand_args("teams", args)
        }

        fn subcommand_args(&self, subcommand: &str, args: &[&str]) -> Command {
            let workspace = self.env.resolve_workspace(&self.env.project_root);
            let mut command = self.env.rimz();
            command
                .args(["--mux", "zellij", subcommand])
                .args(args)
                .env("RIMZ_TEST_SWAP_BIND_AS_WRAPPER", "1")
                .envs(rimz::workspace::pin_env(
                    &workspace.workspace_id,
                    &self.env.project_root,
                ))
                .env("SHELL", &self.shell)
                .env("PATH", path_with_front(&self.shim))
                .env(
                    "RIMZ_TEST_AGENT_ENV_DUMP",
                    self.env.home_root.join("agent.env"),
                )
                .env("RIMZ_ZELLIJ_BIN", zellij_trace_shim())
                .env("RIMZ_TEST_ZELLIJ_LOG", &self.trace)
                .env("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS", "1")
                .env(
                    "RIMZ_PRESENCE_PLUGIN",
                    self.env.home_root.join("presence.wasm"),
                )
                .env(
                    "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                    format!("{} [Created 1s ago]\n", workspace.session_name),
                )
                .env("RIMZ_TEST_ZELLIJ_LIST_PANES", room_panes(&self.kind));
            command.env("ZELLIJ_SESSION_NAME", workspace.session_name);
            command
        }

        fn output(&self, reference: &str) -> Output {
            self.command(reference).bounded_output().unwrap()
        }

        fn trace(&self) -> String {
            std::fs::read_to_string(&self.trace).unwrap_or_default()
        }

        fn layout(&self) -> kdl::KdlDocument {
            let trace = self.trace();
            let layout: String = serde_json::from_str(
                trace
                    .lines()
                    .rev()
                    .find_map(|line| line.strip_prefix("layout-json\t"))
                    .unwrap(),
            )
            .unwrap();
            layout.parse().unwrap()
        }

        fn request(&self) -> ExecRequest {
            let layout = self.layout();
            let (_, argv) = resumed_pane(&layout).unwrap();
            let request = super::decode_exec_request(&argv);
            assert_eq!(request.kind.as_str(), self.kind);
            request
        }

        fn record_uuid(&self) {
            let store = self.env.store();
            let workspace = self.env.resolve_workspace(&self.env.project_root);
            let mut launch = store
                .read_events()
                .unwrap()
                .into_iter()
                .find_map(|event| match event.kind() {
                    rimz::store::event::EventKind::AgentLaunch(payload) => Some(payload),
                    _ => None,
                })
                .unwrap();
            launch.agent_id = UUID.into();
            launch.launch_id = Some("uuid-launch".into());
            launch.agent_name = "uuid-fox".into();
            launch.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_9"));
            store
                .append_event(&EventEnvelope::agent_launched(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    &AgentKind::new_unchecked("claude"),
                    launch,
                ))
                .unwrap();
            let mut ended =
                AgentLifecycleObservation::new(Some(UUID.into()), LifecycleSignal::Ended);
            ended.transcript_path = Some(self.transcript.display().to_string());
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id,
                    &workspace.session_name,
                    "claude",
                    "SessionEnd",
                    &ended,
                ))
                .unwrap();
        }

        #[track_caller]
        fn assert_no_placement(&self) {
            let trace = self.trace();
            assert!(!trace.contains("layout-json\t"), "{trace}");
            assert!(!trace.contains("action\tnew-tab"), "{trace}");
        }

        fn attach_and_end(
            &self,
            params: &LaunchParams,
            effective: Option<rimz::config::Isolation>,
        ) {
            let store = self.env.store();
            let workspace = self.env.resolve_workspace(&self.env.project_root);
            let kind = AgentKind::new_unchecked("claude");
            store
                .attach_agent_pane(
                    &kind,
                    &SESSION.into(),
                    Some(&"saved-launch".into()),
                    &rimz::ids::LoginName::default(),
                    &workspace.session_name,
                    &PaneId::from_parts(MuxName::Zellij, "terminal_2"),
                    rimz::pane::RuntimeOwner::new(
                        rimz::pane::RuntimeOwnerKind::Agent,
                        SESSION,
                        u32::MAX,
                        None,
                    ),
                    params.isolation,
                    effective,
                    Some(params),
                )
                .unwrap();
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id,
                    &workspace.session_name,
                    kind.as_str(),
                    "SessionEnd",
                    &AgentLifecycleObservation::new(Some(SESSION.into()), LifecycleSignal::Ended),
                ))
                .unwrap();
        }
    }

    #[test]
    fn single_session_overrides_are_saved_and_replayed_when_omitted() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture
            .command_args(&[
                "resume",
                "@bright-otter",
                "--isolation",
                "host",
                "--yolo",
                "--model",
                "opus",
                "--effort",
                "low",
                "--fast",
            ])
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let request = fixture.request();
        let params = &request.identity.params;
        assert_eq!(params.isolation, Some(rimz::config::Isolation::Host));
        assert_eq!(params.mode, Some(PermissionMode::Yolo));
        let record = params.record.as_ref().unwrap();
        assert_eq!(record.model.as_deref(), Some("opus"));
        assert_eq!(record.effort.as_deref(), Some("low"));
        assert_eq!(record.fast, Some(true));
        fixture.attach_and_end(params, Some(rimz::config::Isolation::Host));
        let output = fixture.output("@bright-otter");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let replayed = fixture.request();
        assert_eq!(replayed.identity.params.record, params.record);
        assert_eq!(replayed.identity.params.isolation, params.isolation);
        assert_eq!(replayed.identity.params.mode, params.mode);
    }

    #[test]
    fn workflow_resume_refuses_only_a_step_its_run_still_holds() {
        use crate::common::workflow_run as seeded;
        use rimz::store::workflow_run::{Ending, Pin, Starter, Work};

        let mut actual = Vec::new();
        let mut diagnostics = Vec::new();
        for case in ["held", "moved", "ended"] {
            let fixture = Fixture::new(LaunchParams::default(), false, None);
            let store = fixture.env.store();
            let mut record = seeded::record("review", &fixture.cwd, Starter::Hand);
            let mut launch = rimz::store::run::RunRecord::new(
                store.paths().workspace_id.clone(),
                rimz::ids::AgentKind::new_unchecked("claude"),
                PermissionMode::Auto,
                "build".to_owned(),
                fixture.cwd.clone(),
            );
            launch.launch_id = Some("saved-launch".into());
            launch.agent_id = Some(SESSION.into());
            launch.workflow_step = Some(Pin {
                run: record.id.clone(),
                step: 1,
                attempt: 0,
            });
            seeded::open_agent_step(
                &mut record,
                jiff::Timestamp::now(),
                Work::Launch {
                    launches: vec![launch.run_id.to_string()],
                    handle: None,
                },
            );
            if case == "moved" {
                record.open.get_mut(&1).unwrap().attempt = 1;
            }
            if case == "ended" {
                record = seeded::ended(record, Ending::Canceled);
            }
            rimz::harness::run::create(store.paths(), &launch).unwrap();
            seeded::seed(store.paths(), &record);
            let output = fixture.output("@bright-otter");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let run = &record.id;
            let refusal = format!(
                "agent is the launch of step 1 of workflow run `{run}`, which still holds it; \
                 cancel the run with `rimz workflow cancel {run}`, then \
                 `rimz workflow resume {run}` runs it again"
            );
            actual.push((
                case,
                output.status.success(),
                stderr.contains(&refusal),
                !fixture.trace().contains("layout-json\t"),
            ));
            diagnostics.push((case, stdout.into_owned(), stderr.into_owned()));
        }
        assert_eq!(
            actual,
            [
                ("held", false, true, true),
                ("moved", true, false, false),
                ("ended", true, false, false),
            ],
            "{diagnostics:#?}"
        );
    }

    #[test]
    fn single_session_omission_replays_saved_settings_and_refreshes_auto_compact() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let params = LaunchParams {
            record: Some(rimz::agents::LaunchRecord::replay_or_new(
                None,
                Some("opus"),
                Some("low"),
                Some(true),
            )),
            ..Default::default()
        };
        fixture.attach_and_end(&params, None);
        let output = fixture.output("@bright-otter");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut expected_record = params.record.unwrap();
        expected_record.auto_compact = Some(272_000);
        assert_eq!(
            fixture.request().identity.params.record,
            Some(expected_record)
        );
    }

    #[test]
    fn exact_recorded_id_applies_harness_and_tier_overrides_against_the_session() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture
            .command_args(&[
                "worker",
                "--resume=saved-session",
                "--harness",
                "claude",
                "--tier",
                "junior",
            ])
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let request = fixture.request();
        assert_eq!(
            request.identity.params.tier.as_ref().unwrap().tier,
            rimz::config::tiers::ModelTier::Junior
        );
        let record = request.identity.params.record.unwrap();
        assert_eq!(record.model.as_deref(), Some("sonnet"));
        assert_eq!(record.harness.as_deref(), Some("claude"));
        assert_eq!(record.agent, None);
    }

    #[test]
    fn single_session_tier_fallback_records_an_assist_only_after_placement() {
        for argv in [
            ["resume", "@bright-otter"],
            ["worker", "--resume=saved-session"],
        ] {
            for failed_tab in [false, true] {
                let fixture = Fixture::new(LaunchParams::default(), false, None);
                std::fs::write(
                    fixture.env.rimz_home().join("config.toml"),
                    "[agents]\nisolation = 'host'\n[tiers]\njunior = ['sol']\nsenior = ['opus', 'sonnet']\n",
                )
                .unwrap();
                fixture
                    .env
                    .publish_rate_limits(&rimz::agents::RateLimitsCache {
                        entries: [(
                            rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude"))
                                .into(),
                            rimz::agents::RateLimitCacheEntry {
                                limits: rimz::agents::AgentRateLimits {
                                    windows: vec![rimz::agents::RateLimitWindow {
                                        scope: Some(rimz::agents::RateLimitWindowScope {
                                            id: "model:opus".into(),
                                            label: "opus".into(),
                                        }),
                                        used_percentage: Some(100),
                                        resets_at: Some(
                                            jiff::Timestamp::now()
                                                + jiff::SignedDuration::from_secs(3600),
                                        ),
                                        duration_mins: Some(10080),
                                        ..Default::default()
                                    }],
                                },
                                ..Default::default()
                            },
                        )]
                        .into_iter()
                        .collect(),
                        ..Default::default()
                    });
                let mut command = fixture.command_args(&argv);
                command.args(["--tier", "senior"]).env(
                    "RIMZ_TEST_ZELLIJ_ASSIST_LOG",
                    fixture.env.rimz_home().join("logs/assists.log.jsonl"),
                );
                if failed_tab {
                    command.env("RIMZ_TEST_ZELLIJ_FAIL_NEW_TAB", "1");
                }
                let output = command.bounded_output().unwrap();
                assert_eq!(
                    output.status.success(),
                    !failed_tab,
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let request = fixture.request();
                let tier = request.identity.params.tier.as_ref().unwrap();
                assert_eq!(tier.model, "sonnet");
                assert_eq!(tier.skipped[0].model, "opus");
                let assists =
                    rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None);
                assert_eq!(assists.len(), usize::from(!failed_tab));
                assert!(fixture.trace().contains("assists-before-new-tab\t0"));
                if failed_tab {
                    continue;
                }
                let assist = serde_json::to_value(&assists[0]).unwrap();
                assert_eq!(assist["assist"], "tier_fallback");
                assert_eq!(assist["agent_id"], SESSION);
                assert_eq!(assist["label"], NAME);
                assert_eq!(assist["profile"], "worker");
                assert_eq!(assist["model"], "sonnet");
                fixture.attach_and_end(
                    &request.identity.params,
                    Some(rimz::config::Isolation::Host),
                );
                let output = fixture.command("@bright-otter").bounded_output().unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(
                    rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None,)
                        .len(),
                    1
                );
            }
        }
    }

    #[test]
    fn exact_recorded_id_reports_an_unsupported_override_as_a_session_refusal() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let store = fixture.env.store();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let mut saved = store
            .read_events()
            .unwrap()
            .into_iter()
            .find_map(|event| match event.kind() {
                rimz::store::event::EventKind::AgentLaunch(payload) => Some(payload),
                _ => None,
            })
            .unwrap();
        saved.agent_id = "droid-session".into();
        saved.launch_id = Some("droid-launch".into());
        saved.agent_name = "bright-hawk".into();
        saved.launch.profile = None;
        saved.launch.record = None;
        saved.launch.mode = None;
        let kind = AgentKind::new_unchecked("droid");
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &kind,
                saved,
            ))
            .unwrap();
        let mut ended =
            AgentLifecycleObservation::new(Some("droid-session".into()), LifecycleSignal::Ended);
        ended.transcript_path = Some(fixture.transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                kind.as_str(),
                "SessionEnd",
                &ended,
            ))
            .unwrap();
        let output = fixture
            .command_args(&["droid", "--resume=droid-session", "--model", "custom"])
            .bounded_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr
            .lines()
            .find_map(|line| line.split_once("cannot resume @bright-hawk: "))
            .map(|(_, reason)| reason);
        assert_eq!(
            reason,
            Some(
                "droid does not support --model; remove it or pass provider-specific flags after `--`"
            ),
            "{stderr}"
        );
        assert!(!stderr.contains("no longer resolves"), "{stderr}");
        assert!(!fixture.trace().contains("action\tnew-tab"));
    }

    #[test]
    fn exact_adopted_id_applies_launch_overrides() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let projects = fixture.env.home_root.join(".claude/projects/native");
        std::fs::create_dir_all(&projects).unwrap();
        let native_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        std::fs::write(projects.join(format!("{native_id}.jsonl")), format!("{}\n", serde_json::json!({"type":"user", "sessionId":native_id, "cwd":fixture.cwd, "timestamp":"2025-01-01T00:00:00Z", "message":{"role":"user", "content":"hello"}}))).unwrap();
        let output = fixture
            .command_args(&[
                "claude",
                "--resume=aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
                "--model",
                "opus",
                "--yolo",
                "--isolation",
                "host",
            ])
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let request = fixture.request();
        assert_eq!(
            request.identity.params.record.unwrap().model.as_deref(),
            Some("opus")
        );
        assert_eq!(request.identity.params.mode, Some(PermissionMode::Yolo));
        assert_eq!(
            request.identity.params.isolation,
            Some(rimz::config::Isolation::Host)
        );
    }

    #[test]
    fn exact_adopted_deepseek_id_resolves_store_only_session_to_dsh_tui_resume() {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};

        let fixture = Fixture::new(LaunchParams::default(), false, None);
        fixture.env.install_agent_hooks("deepseek");
        let dsh_shim = write_env_dump_shim(&fixture.env, "dsh-tui");
        let native_id = "11111111-2222-4333-8444-555555555555";
        let session_dir = fixture
            .env
            .home_root
            .join(".dsh/sessions/--project-bucket--")
            .join(native_id);
        std::fs::create_dir_all(&session_dir).unwrap();
        let header = serde_json::json!({
            "type": "session",
            "version": 4,
            "id": native_id,
            "createdAt": 1_760_000_000_000_i64,
            "cwd": fixture.cwd,
            "isSeeded": false,
            "delegationDepth": 0
        });
        let turn_end = serde_json::json!({
            "type": "turn/end",
            "seq": 0,
            "time": 1_760_000_001_000_i64,
            "data": { "turn": 1, "reason": { "kind": "completed" } }
        });
        let raw = format!("{header}\n{turn_end}\n");
        std::fs::write(
            session_dir.join("session.v4.jsonl.zstd"),
            compress_to_vec(raw.as_bytes(), CompressionLevel::Fastest),
        )
        .unwrap();

        let output = fixture
            .command_args(&["deepseek", &format!("--resume={native_id}")])
            .env("PATH", path_with_front(&dsh_shim))
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );

        let trace = fixture.trace();
        let layout: String = serde_json::from_str(
            trace
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix("layout-json\t"))
                .unwrap(),
        )
        .unwrap();
        let layout = layout.parse().unwrap();
        let (_, argv) = resumed_pane(&layout).unwrap();
        let request = super::decode_exec_request(&argv);
        assert_eq!(request.kind.as_str(), "deepseek");
        assert_eq!(
            request.action,
            rimz::harness::launch::ExecAction::Resume {
                session_id: native_id.to_owned(),
                extra_args: Vec::new(),
            }
        );
        let def = rimz::agents::find_definition("deepseek").expect("deepseek builtin");
        let compiled = rimz::harness::launch::compile_provider_argv(
            def,
            "deepseek",
            &request.action,
            &fixture.cwd,
        )
        .expect("deepseek resume argv compiles");
        assert_eq!(compiled, vec!["dsh-tui", "--resume", native_id]);
    }

    #[test]
    fn lane_resume_refuses_launch_overrides_as_usage_without_placing_a_pane() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let outputs = [vec![], vec!["#saved"], vec!["-w", "saved"], vec![UUID]].map(|scope| {
            let args = [vec!["resume"], scope, vec!["--yolo"]].concat();
            fixture.command_args(&args).bounded_output().unwrap()
        });
        assert_eq!(
            outputs.each_ref().map(|output| {
                std::str::from_utf8(&output.stderr)
                    .unwrap()
                    .lines()
                    .find_map(|line| line.strip_prefix("error: "))
            }),
            [Some(
                "launch overrides apply to one closed session (@handle or @<session-id>); to change a lane's settings use rimz agents <spec> --continue or rimz teams resume"
            ); 4]
        );
        for output in outputs {
            assert_eq!(output.status.code(), Some(2));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("@handle")
                    && stderr.contains("--continue")
                    && stderr.contains("rimz teams resume"),
                "{stderr}"
            );
            assert!(!stderr.contains("no lane"), "{stderr}");
            fixture.assert_no_placement();
        }
    }

    #[track_caller]
    fn assert_resume_refusal(output: &Output, reason: &str, wrong_cause: &str) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert_eq!(
            stderr.lines().find_map(|line| line.strip_prefix("error: ")),
            Some(reason),
            "{stderr}"
        );
        assert!(!stderr.contains(wrong_cause), "{stderr}");
    }

    #[track_caller]
    fn assert_unrecorded_session_refusal(kinds: &[&str], bg: bool) {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        for kind in kinds {
            let (directory, entry) = match *kind {
                "claude" => (
                    ".claude/projects/native",
                    serde_json::json!({
                        "type": "user",
                        "sessionId": UUID,
                        "cwd": fixture.cwd,
                        "timestamp": "2025-01-01T00:00:00Z",
                        "message": {"role": "user", "content": "hello"}
                    }),
                ),
                "codex" => (
                    ".codex/archived_sessions",
                    serde_json::json!({
                        "type": "session_meta",
                        "timestamp": "2025-01-01T00:00:00Z",
                        "payload": {"id": UUID, "cwd": fixture.cwd}
                    }),
                ),
                _ => unreachable!(),
            };
            let directory = fixture.env.home_root.join(directory);
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(
                directory.join(format!("{UUID}.jsonl")),
                format!("{entry}\n"),
            )
            .unwrap();
        }
        let mut command = fixture.command(UUID);
        if bg {
            command.arg("--bg");
        }
        let output = command.bounded_output().unwrap();
        let homes = kinds
            .iter()
            .map(|kind| {
                format!(
                    "{kind}: {}",
                    fixture.env.home_root.join(format!(".{kind}")).display()
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let commands = kinds
            .iter()
            .map(|kind| {
                format!(
                    "`rimz agents {kind} --resume {UUID}{}`",
                    if bg { " --bg" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join(" or ");
        assert_resume_refusal(
            &output,
            &format!(
                "session `{UUID}` was found in {homes}, but RimZ has not recorded it; nothing was launched; run {commands}; a profile of the same kind may replace the kind name"
            ),
            "no lane",
        );
        fixture.assert_no_placement();
        let agents = fixture
            .env
            .store()
            .runtime_projection(rimz::RuntimeScope::Audit)
            .unwrap()
            .agents;
        assert_eq!(agents.len(), 1, "{agents:?}");
        assert_eq!(agents[0].agent_id, SESSION, "{agents:?}");
    }

    #[test]
    fn bare_unrecorded_claude_session_prints_command_without_launching() {
        assert_unrecorded_session_refusal(&["claude"], false);
    }

    #[test]
    fn background_bare_unrecorded_session_preserves_bg_in_the_command() {
        assert_unrecorded_session_refusal(&["claude"], true);
    }

    #[test]
    fn bare_unrecorded_codex_session_prints_command_without_launching() {
        assert_unrecorded_session_refusal(&["codex"], false);
    }

    #[test]
    fn bare_unrecorded_session_in_several_homes_lists_each_command() {
        assert_unrecorded_session_refusal(&["claude", "codex"], true);
    }

    #[test]
    fn bare_recorded_id_and_prefix_restore_the_recorded_session() {
        let attempts = [
            vec![UUID],
            vec!["aaaaaaaa"],
            vec!["-w", UUID],
            vec![UUID, "--bg"],
        ]
        .map(|scope| {
            let fixture = Fixture::new(LaunchParams::default(), false, None);
            fixture.record_uuid();
            let args = [vec!["resume"], scope].concat();
            let output = fixture.command_args(&args).bounded_output().unwrap();
            (fixture, output)
        });
        assert_eq!(
            attempts.each_ref().map(|(_, output)| (
                output.status.success(),
                String::from_utf8_lossy(&output.stdout).into_owned()
            )),
            std::array::from_fn::<_, 4, _>(|_| (
                true,
                format!("resumed claude:uuid-fox ({UUID})\n")
            )),
            "{:?}",
            attempts
                .each_ref()
                .map(|(_, output)| String::from_utf8_lossy(&output.stderr))
        );
        for (fixture, _) in attempts {
            let request = fixture.request();
            assert!(
                matches!(&request.action, ExecAction::Resume { session_id, .. } if session_id == UUID)
            );
            assert_eq!(request.identity.name.as_deref(), Some("uuid-fox"));
            assert_eq!(
                request
                    .identity
                    .params
                    .lane
                    .as_ref()
                    .filter(|lane| !lane.is_trunk())
                    .map(rimz::ids::Lane::routing_name)
                    .as_ref()
                    .map(rimz::ids::LaneName::as_str),
                Some("saved")
            );
            assert_eq!(request.identity.params.profile.as_deref(), Some("worker"));
            assert_eq!(request.identity.params.mode, Some(PermissionMode::Auto));
            assert_eq!(request.identity.params.model.as_deref(), Some("sonnet"));
            assert!(request.close_pane_on_exit);
        }
    }

    #[test]
    fn session_shaped_lane_wins_over_a_recorded_session_prefix() {
        let fixture = Fixture::new(
            LaunchParams {
                channel: Some("aaaaaaaa".into()),
                ..Default::default()
            },
            false,
            None,
        );
        fixture.record_uuid();
        let output = fixture.output("aaaaaaaa");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "resuming 2 agents in 'aaaaaaaa'\n"
        );
    }

    #[test]
    fn bare_session_id_misses_name_lanes_and_the_homes_searched() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture.output(UUID);
        let home = &fixture.env.home_root;
        assert_resume_refusal(
            &output,
            &format!(
                "no lane and no session matched '{UUID}' in this workspace; lanes: #saved; resume one closed session with `rimz agents resume @<handle>` or a session-id prefix; searched provider homes: claude: {}, codex: {}, deepseek: {}",
                home.join(".claude").display(),
                home.join(".codex").display(),
                home.join(".dsh").display()
            ),
            "RimZ has not recorded it",
        );
        fixture.assert_no_placement();
    }

    #[test]
    fn bare_session_id_miss_explains_when_no_provider_homes_could_be_searched() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[accounts.use\n",
        )
        .unwrap();
        let output = fixture.output(UUID);
        assert_resume_refusal(
            &output,
            &format!(
                "no lane and no session matched '{UUID}' in this workspace; lanes: #saved; resume one closed session with `rimz agents resume @<handle>` or a session-id prefix; no provider homes could be searched"
            ),
            "searched provider homes",
        );
        fixture.assert_no_placement();
    }

    #[test]
    fn bare_session_prefix_misses_explain_the_recorded_only_lookup() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture.output("aaaaaaaa");
        assert_resume_refusal(
            &output,
            "no lane and no session matched 'aaaaaaaa' in this workspace; lanes: #saved; resume one closed session with `rimz agents resume @<handle>` or a session-id prefix; a prefix matches only sessions RimZ recorded; the full id also searches the room account's provider homes",
            "searched provider homes",
        );
        fixture.assert_no_placement();
    }

    #[test]
    fn non_session_lane_misses_list_lanes_and_the_agent_spelling() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture.output("nope");
        assert_resume_refusal(
            &output,
            "no lane 'nope' in this workspace; lanes: #saved; resume one closed session with `rimz agents resume @<handle>` or `@<session-id>`",
            "no session matched",
        );
        fixture.assert_no_placement();
    }

    #[test]
    fn fresh_with_a_recorded_bare_id_keeps_a_lane_only_lookup() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        fixture.record_uuid();
        let output = fixture
            .command(UUID)
            .arg("--fresh")
            .bounded_output()
            .unwrap();
        assert_resume_refusal(
            &output,
            &format!(
                "no lane '{UUID}' in this workspace; lanes: #saved; resume one closed session with `rimz agents resume @<handle>` or `@<session-id>`"
            ),
            "no session matched",
        );
        fixture.assert_no_placement();
    }

    #[test]
    fn session_resume_warns_once_only_when_effective_isolation_changes() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        for (stamp, warns) in [
            (rimz::config::Isolation::Scoped, true),
            (rimz::config::Isolation::Host, false),
        ] {
            fixture.attach_and_end(&LaunchParams::default(), Some(stamp));
            let output = fixture
                .command_args(&["resume", "@bright-otter", "--isolation", "host"])
                .bounded_output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                stderr
                    .lines()
                    .filter(|line| *line == "rimz: @bright-otter ran scoped; resuming under host")
                    .count(),
                usize::from(warns),
                "{stderr}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn single_session_resume_preflights_flag_and_saved_scoped_isolation_before_placement() {
        use rimz::config::Isolation;
        for (stored, flag, succeeds) in [
            (Some(Isolation::Scoped), None, false),
            (Some(Isolation::Host), Some("scoped"), false),
            (Some(Isolation::Scoped), Some("host"), true),
        ] {
            let fixture = Fixture::new(LaunchParams::default(), false, None);
            fixture.attach_and_end(
                &LaunchParams {
                    isolation: stored,
                    ..Default::default()
                },
                None,
            );
            let bwrap = fixture.shim.join("bwrap");
            std::fs::write(&bwrap, "#!/bin/sh\necho fake-bwrap-refuses >&2\nexit 1\n").unwrap();
            std::fs::set_permissions(&bwrap, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            let mut command = fixture.command("@bright-otter");
            if let Some(flag) = flag {
                command.args(["--isolation", flag]);
            }
            let output = command.bounded_output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.success(), succeeds, "{stderr}");
            assert_eq!(fixture.trace().contains("action\tnew-tab"), succeeds);
            if !succeeds {
                assert!(stderr.contains("fake-bwrap-refuses"), "{stderr}");
            }
        }
    }

    #[test]
    fn provider_picker_applies_launch_overrides() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture
            .command_args(&[
                "claude",
                "--resume",
                "--model",
                "opus",
                "--yolo",
                "--new-tab",
            ])
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let request = fixture.request();
        assert!(matches!(request.action, ExecAction::Pick { .. }));
        assert_eq!(
            request.identity.params.record.unwrap().model.as_deref(),
            Some("opus")
        );
        assert_eq!(request.identity.params.mode, Some(PermissionMode::Yolo));
    }

    #[test]
    fn provider_picker_refuses_cross_kind_harness_and_accepts_same_kind() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let refused = fixture
            .command_args(&["claude", "--resume", "--harness", "pi"])
            .bounded_output()
            .unwrap();
        assert!(!refused.status.success(), "{refused:?}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.contains("claude") && stderr.contains("pi"),
            "cross-kind picker --harness must name both kinds: {stderr}"
        );

        let accepted = fixture
            .command_args(&["claude", "--resume", "--harness", "claude", "--new-tab"])
            .bounded_output()
            .unwrap();
        assert!(
            accepted.status.success(),
            "{}",
            String::from_utf8_lossy(&accepted.stderr)
        );
        let request = fixture.request();
        assert!(matches!(request.action, ExecAction::Pick { .. }));
        assert_eq!(
            request.identity.params.record.unwrap().harness.as_deref(),
            Some("claude")
        );
    }

    #[test]
    fn agent_resume_warns_for_its_own_untrusted_repo() {
        assert_relaunch_folder_trust(&["resume", "@bright-otter"], false);
    }

    #[test]
    fn agent_resume_accepts_its_own_trusted_repo() {
        assert_relaunch_folder_trust(&["resume", "@bright-otter"], true);
    }

    #[test]
    fn lane_resume_warns_for_its_own_untrusted_repo() {
        assert_relaunch_folder_trust(&["resume", "#saved"], false);
    }

    #[test]
    fn lane_resume_accepts_its_own_trusted_repo() {
        assert_relaunch_folder_trust(&["resume", "#saved"], true);
    }

    #[test]
    fn fork_warns_for_its_own_untrusted_repo() {
        assert_relaunch_folder_trust(&["fork", "@bright-otter", "--new-tab"], false);
    }

    #[test]
    fn fork_accepts_its_own_trusted_repo() {
        assert_relaunch_folder_trust(&["fork", "@bright-otter", "--new-tab"], true);
    }

    #[test]
    fn fork_recreates_missing_empty_dir_checkout() {
        let env = Env::new();
        let store = env.store();
        let empty_dir = store.paths().empty_room_dir().join(NAME);
        std::fs::create_dir_all(&empty_dir).unwrap();
        let fixture = Fixture::at_cwd(
            env,
            empty_dir.clone(),
            LaunchParams {
                checkout: Some(empty_dir.display().to_string()),
                ..Default::default()
            },
            false,
            None,
            "claude",
        );
        // Provider conversations live in the account home, outside the empty dir.
        let external_transcript = fixture.env.home_root.join("saved-external.jsonl");
        std::fs::write(&external_transcript, "{}\n").unwrap();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let mut obs = AgentLifecycleObservation::new(Some(SESSION.into()), LifecycleSignal::Ended);
        obs.transcript_path = Some(external_transcript.display().to_string());
        fixture
            .env
            .store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &obs,
            ))
            .unwrap();
        std::fs::remove_dir_all(&empty_dir).unwrap();
        assert!(!empty_dir.exists());

        let output = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(
            empty_dir.is_dir(),
            "fork must recreate the missing empty-dir checkout"
        );
    }

    #[test]
    fn fork_prints_its_receipt_on_stdout() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("forked claude:{NAME} ({SESSION}) → @twin\n")
        );
        assert!(!stderr.contains("forked "), "{stderr}");
    }

    #[test]
    fn fork_refuses_under_unreadable_core_config() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let config = fixture.env.rimz_home().join("config.toml");
        std::fs::write(&config, "[middleware]\nlaunch = [\"bad/name\"]\n").unwrap();
        let events_before = fixture.env.store().read_events().unwrap().len();
        let output = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{stderr}");
        assert!(
            stderr.contains("cannot launch:")
                && stderr.contains(&config.display().to_string())
                && stderr.contains("rimz config get"),
            "{stderr}"
        );
        assert!(!stderr.contains("rimz: warning:"), "{stderr}");
        assert_eq!(
            fixture.env.store().read_events().unwrap().len(),
            events_before,
            "refused fork must not append store events"
        );
    }

    #[test]
    fn molt_with_overrides_refuses_under_unreadable_core_config_while_plain_molt_succeeds() {
        let fixture = Fixture::new(LaunchParams::default(), true, None);
        let config = fixture.env.rimz_home().join("config.toml");
        std::fs::write(&config, "[middleware]\nlaunch = [\"bad/name\"]\n").unwrap();
        let events_before = fixture.env.store().read_events().unwrap().len();

        let refused = fixture
            .command_args(&["molt", "--model", "claude-sonnet-4-6", "continue the work"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        let refused_stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(!refused.status.success(), "{refused_stderr}");
        assert!(
            refused_stderr.contains("cannot launch:")
                && refused_stderr.contains(&config.display().to_string())
                && refused_stderr.contains("rimz config get"),
            "{refused_stderr}"
        );
        assert!(
            !refused_stderr.contains("rimz: warning:"),
            "{refused_stderr}"
        );
        assert_eq!(
            fixture.env.store().read_events().unwrap().len(),
            events_before,
            "refused molt with overrides must not append store events"
        );

        let plain = fixture
            .command_args(&["molt", "continue the work"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        let plain_stderr = String::from_utf8_lossy(&plain.stderr);
        assert!(
            plain.status.success(),
            "plain molt without overrides must still succeed under unreadable core:\n{plain_stderr}"
        );
    }

    fn install_named_codex_account(fixture: &Fixture, name: &str) -> PathBuf {
        let home = fixture.env.home_root.join(format!("codex-{name}"));
        std::fs::create_dir_all(&home).unwrap();
        let install = fixture
            .env
            .rimz()
            .args(["hooks", "install", "codex"])
            .env("CODEX_HOME", &home)
            .bounded_output()
            .unwrap();
        assert!(
            install.status.success(),
            "{}",
            String::from_utf8_lossy(&install.stderr)
        );
        let config = home.join("config.toml");
        trust_codex_projects_at(&config, &[&fixture.env.project_root, &fixture.cwd]);
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            format!(
                "[agents]\nisolation = 'host'\n[accounts.codex.{name}]\nhome = '{}'\n",
                home.display()
            ),
        )
        .unwrap();
        config
    }

    #[test]
    fn team_seat_continue_advises_standalone_fix_and_resumes_after_trust() {
        if crate::common::git::git_missing() {
            return;
        }
        for (account, expected_fix) in [
            (None, "rimz agents codex"),
            (Some("work"), "rimz agents codex --account work"),
        ] {
            let env = Env::new();
            crate::common::git::init_repo(&env.project_root);
            let cwd = env.home_root.join("worktree-forge");
            crate::common::git::git(
                &env.project_root,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "forge",
                    cwd.to_str().unwrap(),
                ],
            );
            let lane = rimz::harness::lanes::directory_channel(&env.project_root, &cwd)
                .expect("linked worktree resolves a non-trunk lane");
            let fixture = Fixture::at_cwd(
                env,
                cwd,
                LaunchParams {
                    team: Some("forge".into()),
                    role: Some("worker".into()),
                    profile: Some("forge.worker".into()),
                    channel: Some(lane.as_str().into()),
                    login: account.map(|name| name.parse().unwrap()),
                    ..Default::default()
                },
                false,
                None,
                "codex",
            );
            fixture.env.install_agent_hooks("claude");
            // Seed a live teammate in the team's linked worktree lane so running a bare role
            // or profile name from that checkout hits channel qualification. Leave
            // `runtime_owner` unset so ancestry checks never treat the test runner as the caller.
            let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
            let store = fixture.env.store();
            store
                .append_event(&EventEnvelope::agent_launched(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    &AgentKind::new_unchecked("claude"),
                    AgentLaunchPayload {
                        system_prompt_digest: None,
                        agent_id: "live-scout".into(),
                        launch_id: Some("live-scout-launch".into()),
                        agent_name: "scout".into(),
                        agent_name_explicit: true,
                        launch: LaunchParams {
                            team: Some("forge".into()),
                            role: Some("scout".into()),
                            profile: Some("forge.scout".into()),
                            lane: Some(crate::common::wait::stamped_lane(
                                &fixture.env,
                                &fixture.cwd,
                                lane.as_str(),
                            )),
                            mode: Some(PermissionMode::Auto),
                            isolation: Some(rimz::config::Isolation::Host),
                            ..Default::default()
                        },
                        state: AgentLaunchState::Bound,
                        run_id: None,
                        pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_9")),
                        runtime_owner: None,
                        worktree_path: Some(fixture.cwd.display().to_string()),
                        worktree_branch: Some("forge".into()),
                        prompt: None,
                        description: None,
                    },
                ))
                .unwrap();
            let scout_obs = AgentLifecycleObservation::new(
                Some("live-scout".into()),
                LifecycleSignal::Registered,
            );
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id,
                    &workspace.session_name,
                    "claude",
                    "SessionStart",
                    &scout_obs,
                ))
                .unwrap();
            assert_eq!(
                rimz::address::channel_team(&store.snapshot_cached().unwrap().agents, &lane,),
                Some("forge"),
                "live teammate must pin the worktree lane to team `forge`"
            );

            let default_config = fixture.env.agent_config_path("codex");
            trust_codex_projects_at(&default_config, &[&fixture.env.project_root, &fixture.cwd]);
            let target_config = if let Some(name) = account {
                // Trust `default` so reaching the watched notice proves the printed fix
                // opened the named account's trust prompt rather than the room default.
                trust_codex_hooks(&fixture.env);
                install_named_codex_account(&fixture, name)
            } else {
                default_config
            };
            write_definition(
                &fixture.env,
                "agents",
                "scout",
                "description: Scout\nharness: claude\nmode: ask\ntools: []",
                "Scout.",
            );
            write_definition(
                &fixture.env,
                "teams",
                "forge",
                "description: Forge\nleader: scout\nlayout: scout,worker\nstages: [Plan, Build]\nroles:\n  - {profile: scout, owns: [Plan]}\n  - {profile: worker, owns: [Build]}",
                "Work.",
            );
            let account_label = account.unwrap_or("default");

            // 1. Human seat resume from the team's worktree lane refuses with a bare-kind fix.
            let refused = fixture
                .command_args(&["forge.worker", "--continue"])
                .current_dir(&fixture.cwd)
                .bounded_output()
                .unwrap();
            let refused_stderr = String::from_utf8_lossy(&refused.stderr);
            assert!(
                !refused.status.success(),
                "account={account_label}: {refused_stderr}"
            );
            assert!(
                refused_stderr.contains(&format!(
                    "team launch refused: codex account `{account_label}` has untrusted RimZ hooks, and only the user can trust them."
                )),
                "account={account_label} stderr:\n{refused_stderr}"
            );
            assert!(
                !refused_stderr.contains("forge.worker --continue"),
                "account={account_label} must not advise the refused seat command:\n{refused_stderr}"
            );
            assert!(
                !fixture.trace.exists(),
                "account={account_label}: a refused seat resume must not reach the mux"
            );

            // 2. Running the printed fix from the team's worktree lane while `@scout` is live must
            //    open the watched pane for that account rather than hitting lane qualification
            //    (`AmbiguousInChannel`) or looping back into the Team class.
            let printed = crate::common::extract_hook_trust_fix(&refused_stderr);
            let mut fix_args: Vec<&str> = printed
                .strip_prefix("rimz agents ")
                .unwrap_or_else(|| panic!("expected `rimz agents ...` fix, got `{printed}`"))
                .split_whitespace()
                .collect();
            fix_args.extend(["--bg", "--new-pane"]);
            let watched = fixture
                .command_args(&fix_args)
                .current_dir(&fixture.cwd)
                .env("ZELLIJ_PANE_ID", "1")
                .bounded_output()
                .unwrap();
            let watched_stderr = String::from_utf8_lossy(&watched.stderr);
            assert!(
                watched.status.success(),
                "account={account_label} printed fix `{printed}` failed in live team lane:\n{watched_stderr}"
            );
            assert_eq!(printed, expected_fix, "account={account_label}");
            assert!(
                refused_stderr.contains(&format!(
                    "ask the user to run `{expected_fix}` once and choose \"Trust all and continue\"."
                )),
                "account={account_label} stderr:\n{refused_stderr}"
            );
            assert!(
                watched_stderr.contains(&format!(
                    "rimz: codex account `{account_label}` has untrusted RimZ hooks. Codex will ask you to trust them in the new pane: choose \"Trust all and continue\", or RimZ cannot track this agent."
                )),
                "account={account_label} watched stderr:\n{watched_stderr}"
            );
            assert!(
                !watched_stderr.contains("launch refused"),
                "account={account_label} watched stderr:\n{watched_stderr}"
            );
            assert!(
                fixture.trace().contains("new-pane"),
                "account={account_label} watched launch must open a pane:\n{}",
                fixture.trace()
            );

            // 3. Agent-started seat resume still refuses under the Agent class with the same fix.
            if account.is_none() {
                std::fs::remove_file(&fixture.trace).unwrap();
                crate::common::wait::register_calling_agent(&fixture.env);
                let agent_refused = fixture
                    .command_args(&["forge.worker", "--continue"])
                    .current_dir(&fixture.cwd)
                    .env("RIMZ_AGENT_KIND", "claude")
                    .env("RIMZ_AGENT_ID", "launch-session")
                    .bounded_output()
                    .unwrap();
                let agent_stderr = String::from_utf8_lossy(&agent_refused.stderr);
                assert!(
                    !agent_refused.status.success(),
                    "agent-started seat resume must refuse:\n{agent_stderr}"
                );
                assert!(
                    agent_stderr.contains(
                        "agent-started launch refused: codex account `default` has untrusted RimZ hooks, and only the user can trust them."
                    ),
                    "{agent_stderr}"
                );
                assert!(
                    agent_stderr.contains(&format!(
                        "ask the user to run `{expected_fix}` once and choose \"Trust all and continue\"."
                    )),
                    "{agent_stderr}"
                );
                assert!(
                    !agent_stderr.contains("forge.worker --continue"),
                    "{agent_stderr}"
                );
                assert!(
                    !fixture.trace.exists(),
                    "an agent-started refused seat resume must not reach the mux"
                );
            } else {
                std::fs::remove_file(&fixture.trace).unwrap();
            }

            // 4. Once that account's hooks are trusted, the seat resume succeeds.
            rimz::agents::trust_hook_config_for_test(&target_config, &[]).unwrap();
            let resumed = fixture
                .command_args(&["forge.worker", "--continue"])
                .current_dir(&fixture.cwd)
                .bounded_output()
                .unwrap();
            let resumed_stderr = String::from_utf8_lossy(&resumed.stderr);
            assert!(
                resumed.status.success(),
                "account={account_label} seat resume after trust failed:\n{resumed_stderr}"
            );
            assert!(
                !resumed_stderr.contains("untrusted RimZ hooks"),
                "account={account_label} stderr:\n{resumed_stderr}"
            );
            let request = fixture.request();
            assert_eq!(
                request.identity.params.role.as_deref(),
                Some("worker"),
                "account={account_label}"
            );
            assert_eq!(
                request.identity.params.login.as_ref().map(|l| l.as_str()),
                account,
                "account={account_label}"
            );
        }
    }

    #[test]
    fn whole_team_resume_advises_standalone_fix_for_untrusted_seat() {
        for (fresh_codex_seat, expected_account, expected_fix) in [
            (false, "work", "rimz agents codex --account work"),
            (true, "default", "rimz agents codex"),
        ] {
            let env = Env::new();
            let cwd = env.project_root.join("checkout");
            let fixture = Fixture::at_cwd(
                env,
                cwd,
                LaunchParams {
                    team: Some("forge".into()),
                    role: Some(if fresh_codex_seat { "planner" } else { "coder" }.into()),
                    login: (!fresh_codex_seat).then(|| "work".parse().unwrap()),
                    ..Default::default()
                },
                false,
                None,
                if fresh_codex_seat { "claude" } else { "codex" },
            );
            if fresh_codex_seat {
                fixture.env.install_agent_hooks("codex");
                trust_codex_projects_at(
                    &fixture.env.agent_config_path("codex"),
                    &[&fixture.env.project_root, &fixture.cwd],
                );
                write_definition(
                    &fixture.env,
                    "agents",
                    "worker",
                    "description: Worker\nharness: codex\nmode: ask\ntools: []",
                    "Work.",
                );
            } else {
                fixture.env.install_agent_hooks("claude");
                trust_codex_hooks(&fixture.env);
                trust_codex_projects_at(
                    &fixture.env.agent_config_path("codex"),
                    &[&fixture.env.project_root, &fixture.cwd],
                );
                install_named_codex_account(&fixture, "work");
            }
            write_definition(
                &fixture.env,
                "agents",
                "planner",
                "description: Planner\nharness: claude\nmode: ask\ntools: []",
                "Plan.",
            );
            write_definition(
                &fixture.env,
                "teams",
                "forge",
                "description: Forge\nleader: planner\nlayout: planner,coder\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: planner, owns: [Plan]}\n  - {role: coder, profile: worker, owns: [Build]}",
                "Work.",
            );

            for (label, mut command) in [
                (
                    "agents --continue",
                    fixture.command_args(&["forge", "--continue"]),
                ),
                ("teams resume", fixture.teams_args(&["resume", "forge"])),
            ] {
                let output = command.bounded_output().unwrap();
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(
                    !output.status.success(),
                    "fresh={fresh_codex_seat} {label}: {stderr}"
                );
                for expected in [
                    format!(
                        "team launch refused: codex account `{expected_account}` has untrusted RimZ hooks, and only the user can trust them."
                    ),
                    format!(
                        "ask the user to run `{expected_fix}` once and choose \"Trust all and continue\"."
                    ),
                ] {
                    assert!(
                        stderr.contains(&expected),
                        "fresh={fresh_codex_seat} {label} missing {expected:?} in:\n{stderr}"
                    );
                }
                assert!(
                    !stderr.contains("forge.coder --continue"),
                    "fresh={fresh_codex_seat} {label} must not advise the refused seat command:\n{stderr}"
                );
                assert!(
                    !stderr.contains("rimz agents worker"),
                    "fresh={fresh_codex_seat} {label} must name the bare kind, not a profile:\n{stderr}"
                );
                assert!(
                    !fixture.trace.exists(),
                    "fresh={fresh_codex_seat} {label}: a refused whole-team resume must not reach the mux"
                );
            }
        }
    }

    #[test]
    fn lane_resume_fresh_refuses_under_unreadable_core_while_recorded_restore_succeeds() {
        let env = Env::new();
        let cwd = env.project_root.join("checkout");
        let fixture = Fixture::at_cwd(
            env,
            cwd,
            LaunchParams {
                team: Some("solo".into()),
                role: Some("lead".into()),
                ..Default::default()
            },
            false,
            None,
            "claude",
        );
        write_definition(
            &fixture.env,
            "teams",
            "solo",
            "description: Solo\nleader: lead\nlayout: lead\nstages: [Build]\nroles:\n  - {role: lead, profile: worker, owns: [Build]}",
            "Work.",
        );
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let pin = fixture
            .env
            .rimz()
            .envs(rimz::workspace::pin_env(
                &workspace.workspace_id,
                &fixture.env.project_root,
            ))
            .args(["accounts", "use", "claude", "default"])
            .bounded_output()
            .unwrap();
        assert!(pin.status.success(), "{pin:?}");

        let config = fixture.env.rimz_home().join("config.toml");
        std::fs::write(&config, "[middleware]\nlaunch = [\"bad/name\"]\n").unwrap();
        let events_before = fixture.env.store().read_events().unwrap().len();

        let fresh = fixture
            .command_args(&["resume", "saved", "--fresh"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&fresh.stderr);
        assert!(
            !fresh.status.success(),
            "lane --fresh under unreadable core must refuse:\nstdout: {}\nstderr: {stderr}",
            String::from_utf8_lossy(&fresh.stdout)
        );
        assert!(
            stderr.contains("cannot launch:")
                && stderr.contains(&config.display().to_string())
                && stderr.contains("rimz config get"),
            "lane --fresh refusal missing details:\n{stderr}"
        );
        assert_eq!(
            fixture.env.store().read_events().unwrap().len(),
            events_before,
            "refused lane --fresh must not write a launch batch"
        );
        let trace = fixture.trace();
        assert!(
            !trace.contains("layout-json\t") && !trace.contains("action\tnew-tab"),
            "refused lane --fresh must not open a tab:\n{trace}"
        );

        let replay = fixture
            .command_args(&["resume", "saved"])
            .bounded_output()
            .unwrap();
        assert!(
            replay.status.success(),
            "pure recorded lane restore must stay allowed under unreadable core:\n{}",
            String::from_utf8_lossy(&replay.stderr)
        );
        assert!(
            fixture.trace().contains("action\tnew-tab"),
            "recorded restore must open its tab:\n{}",
            fixture.trace()
        );
    }

    #[test]
    fn ordinary_lane_resume_with_fresh_team_seat_refuses_under_unreadable_core_config() {
        let fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &fixture.env,
            "teams",
            "pair",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Pair.",
        );
        let config = fixture.env.rimz_home().join("config.toml");
        std::fs::write(&config, "[middleware]\nlaunch = [\"bad/name\"]\n").unwrap();
        let events_before = fixture.env.store().read_events().unwrap().len();

        let output = fixture
            .command_args(&["resume", "saved"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
            "ordinary lane resume with fresh team seat under unreadable core must exit 122:\n{stderr}"
        );
        assert!(
            stderr.contains("cannot launch:")
                && stderr.contains(&config.display().to_string())
                && stderr.contains("rimz config get"),
            "ordinary lane resume refusal missing details:\n{stderr}"
        );
        let events_after = fixture.env.store().read_events().unwrap();
        assert_eq!(
            events_after.len(),
            events_before,
            "refused lane refill must not write events: {events_after:?}"
        );
        fixture.assert_no_placement();
    }

    #[test]
    fn team_continue_and_teams_resume_route_each_seat_on_its_own_login_availability() {
        use rimz::agents::account::{RateLimitCacheEntry, RateLimitsCache};

        let fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                login: Some("personal".parse().unwrap()),
                ..Default::default()
            },
            false,
            None,
        );
        let personal_home = fixture.env.home_root.join("claude-personal");
        let work_home = fixture.env.home_root.join("claude-work");
        for home in [&personal_home, &work_home] {
            std::fs::create_dir_all(home).unwrap();
            let mut env = std::collections::BTreeMap::from([
                (
                    "HOME".to_owned(),
                    fixture.env.home_root.display().to_string(),
                ),
                ("CLAUDE_CONFIG_DIR".to_owned(), home.display().to_string()),
            ]);
            rimz::agents::find_definition("claude")
                .unwrap()
                .managed_integration()
                .unwrap()
                .install(&env, Default::default())
                .unwrap();
            env.clear();
        }
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            format!(
                "[tiers]\njunior = []\nsenior = ['claude-opus-4-6', 'claude-sonnet-4-6']\n\
                 [accounts.claude.personal]\nhome = '{}'\n\
                 [accounts.claude.work]\nhome = '{}'\n",
                personal_home.display(),
                work_home.display(),
            ),
        )
        .unwrap();
        let store = fixture.env.store();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let claude = AgentKind::new_unchecked("claude");
        let work: rimz::ids::LoginName = "work".parse().unwrap();
        let personal: rimz::ids::LoginName = "personal".parse().unwrap();
        store.switch_room_login(&workspace, &claude, &work).unwrap();

        write_definition(
            &fixture.env,
            "agents",
            "routed",
            "description: Tier-routed Claude\ntier: senior\nmode: ask\ntools: []",
            "Route.",
        );
        write_definition(
            &fixture.env,
            "teams",
            "pair",
            "description: Single-provider pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - role: planner\n    profile: routed\n    owns: [Plan]\n  - role: coder\n    profile: routed\n    owns: [Build]",
            "Pair.",
        );

        // Mark `claude@personal` spent on `claude-opus-4-6`; room default `claude@work` is healthy.
        let now = jiff::Timestamp::now();
        let reset = now + jiff::SignedDuration::from_hours(1);
        let personal_key = rimz::ids::LoginKey {
            kind: claude.clone(),
            name: personal,
        };
        fixture.env.runtime_paths().ensure_dirs().unwrap();
        fixture.env.publish_rate_limits(&RateLimitsCache {
            entries: [(
                personal_key.into(),
                RateLimitCacheEntry {
                    limits: rimz::agents::AgentRateLimits {
                        windows: vec![rimz::agents::RateLimitWindow {
                            scope: Some(rimz::agents::RateLimitWindowScope {
                                id: "model:claude-opus-4-6".to_owned(),
                                label: "opu".to_owned(),
                            }),
                            used_percentage: Some(100),
                            duration_mins: Some(300),
                            resets_at: Some(reset),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        });

        // 1. `rimz agents pair --continue --tier senior` and `rimz teams resume pair --tier
        //    senior`:
        // resumed `planner` routes on spent `personal` (`sonnet`); fresh `coder` routes on healthy
        // room account `work` (`opus`), never on sibling's `personal`.
        for (label, mut cmd) in [
            (
                "agents --continue",
                fixture.command_args(&["pair", "--continue", "--tier", "senior"]),
            ),
            (
                "teams resume",
                fixture.teams_args(&["resume", "pair", "--tier", "senior"]),
            ),
        ] {
            std::fs::write(&fixture.trace, "").unwrap();
            let output = cmd.bounded_output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{label}: {stderr}");
            let requests = all_exec_requests(&fixture.trace());
            assert_eq!(requests.len(), 2, "{label}: {requests:?}");
            let planner = requests
                .iter()
                .find(|req| req.identity.params.role.as_deref() == Some("planner"))
                .expect("planner seat");
            let coder = requests
                .iter()
                .find(|req| req.identity.params.role.as_deref() == Some("coder"))
                .expect("coder seat");
            assert_eq!(
                planner.identity.params.login.as_ref().map(|l| l.as_str()),
                Some("personal"),
                "{label}"
            );
            assert_eq!(
                planner.identity.params.model.as_deref(),
                Some("claude-sonnet-4-6"),
                "{label}: resumed planner must route on spent `personal`"
            );
            assert_eq!(
                coder.identity.params.login.as_ref().map(|l| l.as_str()),
                Some("work"),
                "{label}"
            );
            assert_eq!(
                coder.identity.params.model.as_deref(),
                Some("claude-opus-4-6"),
                "{label}: fresh coder must route on healthy room account `work`, not sibling's `personal`"
            );
        }

        // 2. Mirror: two resumed seats on two logins (`planner` on spent `personal`,
        // `coder` on healthy `work`); each routes on its own login regardless of order.
        let mut coder_launch = store
            .read_events()
            .unwrap()
            .into_iter()
            .find_map(|event| match event.kind() {
                rimz::store::event::EventKind::AgentLaunch(payload)
                    if payload.agent_id.as_str() == SESSION =>
                {
                    Some(payload)
                }
                _ => None,
            })
            .unwrap();
        coder_launch.agent_id = "coder-session".into();
        coder_launch.launch_id = Some("coder-launch".into());
        coder_launch.agent_name = "quiet-cedar".into();
        coder_launch.launch.team = Some("pair".into());
        coder_launch.launch.role = Some("coder".into());
        coder_launch.launch.login = Some(work.clone());
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &claude,
                coder_launch,
            ))
            .unwrap();
        let mut coder_end =
            AgentLifecycleObservation::new(Some("coder-session".into()), LifecycleSignal::Ended);
        coder_end.transcript_path = Some(fixture.transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &coder_end,
            ))
            .unwrap();

        std::fs::write(&fixture.trace, "").unwrap();
        let output = fixture
            .command_args(&["pair", "--continue", "--tier", "senior"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let requests = all_exec_requests(&fixture.trace());
        assert_eq!(requests.len(), 2, "{requests:?}");
        let planner = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("planner"))
            .expect("planner seat");
        let coder = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("coder"))
            .expect("coder seat");
        assert_eq!(
            planner.identity.params.model.as_deref(),
            Some("claude-sonnet-4-6"),
            "planner on spent `personal` must fall back to sonnet"
        );
        assert_eq!(
            coder.identity.params.model.as_deref(),
            Some("claude-opus-4-6"),
            "coder on healthy `work` must keep opus"
        );
    }

    #[test]
    fn molt_warns_for_its_own_untrusted_repo() {
        assert_relaunch_folder_trust(&["molt", "continue the work"], false);
    }

    #[test]
    fn molt_accepts_its_own_trusted_repo() {
        assert_relaunch_folder_trust(&["molt", "continue the work"], true);
    }

    fn assert_relaunch_folder_trust(args: &[&str], agent_trusted: bool) {
        if crate::common::git::git_missing() {
            return;
        }
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);
        let cwd = env.home_root.join("agent-repo");
        std::fs::create_dir_all(&cwd).unwrap();
        crate::common::git::init_repo(&cwd);
        crate::common::trust_claude_project(
            &env,
            if agent_trusted {
                &cwd
            } else {
                &env.project_root
            },
        );
        let fixture = Fixture::at_cwd(
            env,
            cwd,
            LaunchParams::default(),
            args[0] == "molt",
            None,
            "claude",
        );
        let mut command = fixture.command_args(args);
        if args[0] == "molt" {
            command
                .env("RIMZ_AGENT_KIND", "claude")
                .env("RIMZ_AGENT_ID", "saved-launch");
        }
        let output = command.bounded_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        if agent_trusted {
            assert!(!stderr.contains("no trust decision"), "{stderr}");
        } else {
            assert!(
                stderr.contains(&format!(
                    "claude has no trust decision for `{}`",
                    fixture.cwd.display()
                )),
                "{stderr}"
            );
        }
    }

    #[test]
    fn ended_solo_name_and_session_prefix_restore_the_recorded_session() {
        for reference in ["@bright-otter", "@saved-sess"] {
            let fixture = Fixture::new(LaunchParams::default(), false, None);
            let store = fixture.env.store();
            let mut newer = store
                .read_events()
                .unwrap()
                .into_iter()
                .find_map(|event| match event.kind() {
                    rimz::store::event::EventKind::AgentLaunch(payload) => Some(payload),
                    _ => None,
                })
                .unwrap();
            newer.agent_id = "newer-session".into();
            newer.launch_id = Some("newer-launch".into());
            newer.agent_name = "newer-fox".into();
            newer.runtime_owner = Some(rimz::store::runtime::current_process_owner(
                rimz::pane::RuntimeOwnerKind::Agent,
                "newer-session",
            ));
            let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
            store
                .append_event(&EventEnvelope::agent_launched(
                    workspace.workspace_id,
                    &workspace.session_name,
                    &AgentKind::new_unchecked("claude"),
                    newer,
                ))
                .unwrap();
            let output = fixture.output(reference);
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                "resumed claude:bright-otter (saved-session)\n"
            );
            let trace = fixture.trace();
            assert_eq!(
                trace
                    .lines()
                    .filter(|line| line.contains("action\tnew-tab"))
                    .count(),
                1,
                "{trace}"
            );
            let layout: String = serde_json::from_str(
                trace
                    .lines()
                    .find_map(|line| line.strip_prefix("layout-json\t"))
                    .unwrap(),
            )
            .unwrap();
            let layout: kdl::KdlDocument = layout.parse().unwrap();
            let (pane, argv) = resumed_pane(&layout).unwrap();
            assert_eq!(
                pane.get("cwd").unwrap().value().as_string(),
                Some(fixture.cwd.to_str().unwrap())
            );
            let request = super::decode_exec_request(&argv);
            assert_eq!(request.kind.as_str(), "claude");
            assert!(
                matches!(&request.action, ExecAction::Resume { session_id, .. } if session_id == SESSION)
            );
            assert_eq!(request.identity.name.as_deref(), Some(NAME));
            assert_eq!(
                request
                    .identity
                    .params
                    .lane
                    .as_ref()
                    .filter(|lane| !lane.is_trunk())
                    .map(rimz::ids::Lane::routing_name)
                    .as_ref()
                    .map(rimz::ids::LaneName::as_str),
                Some("saved")
            );
            assert_eq!(request.identity.params.profile.as_deref(), Some("worker"));
            assert_eq!(request.identity.params.mode, Some(PermissionMode::Auto));
            assert_eq!(request.identity.params.model.as_deref(), Some("sonnet"));
            assert!(request.close_pane_on_exit);
        }
    }

    #[test]
    fn lane_resume_ignores_ended_empty_dir_child_with_removed_login() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let store = fixture.env.store();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let cwd = store.paths().empty_agent_dir("old-child");
        let mut child = registered(
            "old-child",
            "old-child",
            "terminal_9",
            cwd.to_str().unwrap(),
            "main",
        );
        child.launch.checkout = Some(fixture.cwd.display().to_string());
        child.launch.lane = Some(crate::common::wait::stamped_lane(
            &fixture.env,
            &fixture.cwd,
            "saved",
        ));
        child.launch.login = Some("removed".parse().unwrap());
        child.launch.parent_agent_id = Some(SESSION.into());
        child.launch.parent_agent_kind = Some(AgentKind::new_unchecked("claude"));
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionStart",
                &child,
            ))
            .unwrap();
        child.signal = LifecycleSignal::Ended;
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &child,
            ))
            .unwrap();
        let output = fixture.output("#saved");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !cwd.exists(),
            "a child not being resumed must not have its directory recreated"
        );
    }

    #[test]
    fn exact_provider_id_keeps_the_recorded_handle() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture
            .command_args(&["claude", "--resume", SESSION])
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "resumed claude:bright-otter (saved-session)\n"
        );
        assert!(fixture.trace().contains("action\tnew-tab"));
    }

    #[test]
    fn exact_provider_id_refusals_name_the_existing_session_action() {
        for (kind, live, launch, hint) in [
            (
                "codex",
                false,
                LaunchParams::default(),
                "rimz agents resume @bright-otter",
            ),
            (
                "claude",
                true,
                LaunchParams::default(),
                "rimz agents focus @bright-otter",
            ),
            (
                "claude",
                false,
                LaunchParams {
                    team: Some("forge".into()),
                    role: Some("coder".into()),
                    ..Default::default()
                },
                "rimz agents resume @bright-otter",
            ),
        ] {
            let fixture = Fixture::new(launch, live, None);
            let output = fixture
                .command_args(&[kind, "--resume", SESSION])
                .bounded_output()
                .unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains(hint), "{error}");
            assert!(!output.status.success());
            assert!(!fixture.trace().contains("action\tnew-tab"));
        }
    }

    #[test]
    fn provider_picker_launches_a_fresh_identity_with_profile_posture() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture
            .command_args(&["worker", "--resume", "--new-tab"])
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let receipt = String::from_utf8_lossy(&output.stdout);
        assert!(
            receipt.contains("claude") && receipt.contains("picker") && receipt.contains("#root"),
            "{receipt}"
        );
        assert!(!receipt.contains(SESSION), "{receipt}");
        let trace = fixture.trace();
        let layout: String = serde_json::from_str(
            trace
                .lines()
                .find_map(|line| line.strip_prefix("layout-json\t"))
                .unwrap(),
        )
        .unwrap();
        let layout: kdl::KdlDocument = layout.parse().unwrap();
        let (_, argv) = resumed_pane(&layout).unwrap();
        let request = super::decode_exec_request(&argv);
        assert_eq!(request.kind.as_str(), "claude");
        assert_eq!(
            serde_json::to_value(&request.action).unwrap()["action"],
            "pick"
        );
        assert!(request.identity.name.is_some());
        assert!(request.identity.launch_id.is_some());
        assert_ne!(request.identity.name.as_deref(), Some(NAME));
        assert_eq!(request.identity.params.profile.as_deref(), Some("worker"));
        assert_eq!(request.identity.params.model.as_deref(), Some("sonnet"));
        assert_eq!(request.identity.params.mode, Some(PermissionMode::Ask));
    }

    #[test]
    fn provider_resume_refusals_explain_scope_picker_and_search_home() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        for (args, hint) in [
            (vec!["claude,codex", "--resume"], "--continue"),
            (vec!["grok", "--resume"], "--resume=<id>"),
            (vec!["pi", "--resume=unrecorded-id"], "--resume to choose"),
            (vec!["claude", "--resume=absent-id"], "absent-id"),
        ] {
            let output = fixture.command_args(&args).bounded_output().unwrap();
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains(hint), "{error}");
            assert!(!output.status.success());
            if args.contains(&"--resume=absent-id") {
                assert!(
                    error.contains("claude") && error.contains(".claude"),
                    "{error}"
                );
            }
            assert!(!fixture.trace().contains("action\tnew-tab"));
        }
    }

    #[test]
    fn live_session_in_another_channel_is_refused_with_focus() {
        let fixture = Fixture::new(LaunchParams::default(), true, None);
        let output = fixture.output("@bright-otter");
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("claude:bright-otter")
                && stderr.contains("still live")
                && stderr.contains("rimz agents focus @bright-otter"),
            "{stderr}"
        );
        assert!(!fixture.trace().contains("action\tnew-tab"));
    }

    #[test]
    fn closed_team_member_reopens_by_exact_session_with_team_prompt_and_notes() {
        let fixture = Fixture::new(
            LaunchParams {
                profile: Some("forge.coder".into()),
                team: Some("forge".into()),
                role: Some("coder".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &fixture.env,
            "teams",
            "forge",
            "description: Forge team\nleader: coder\nstages: [Plan, Build]\nroles:\n  - role: coder\n    profile: worker\n    effort: high\n    owns: [Build]\n  - role: reviewer\n    profile: worker\n    owns: [Plan]",
            "Team instructions.",
        );
        let output = fixture.output("@bright-otter");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(
            !stderr.contains("without team prompt") && !stderr.contains("team `forge`"),
            "{stderr}"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("resumed claude:{NAME} ({SESSION})\n")
        );
        let request = fixture.request();
        assert!(matches!(
            request.action,
            ExecAction::Resume { ref session_id, .. } if session_id == SESSION
        ));
        assert_eq!(request.identity.name.as_deref(), Some(NAME));
        assert_eq!(request.identity.launch_id.as_deref(), Some("saved-launch"));
        assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
        assert_eq!(request.identity.params.role.as_deref(), Some("coder"));
        assert_eq!(request.identity.params.effort.as_deref(), Some("high"));
        assert_eq!(
            request
                .identity
                .params
                .lane
                .as_ref()
                .map(|lane| lane.routing_name().as_str().to_owned())
                .as_deref(),
            Some("saved")
        );
        assert!(request.team_prompt.is_some());
        assert!(
            fixture.cwd.join(".rimz/team").is_symlink(),
            "team notes symlink must be registered on resume"
        );
    }

    #[test]
    fn closed_named_lane_worktree_team_seat_reopens_by_exact_session_in_its_worktree_and_lane() {
        if crate::common::git::git_missing() {
            return;
        }
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);
        env.record(&env.project_root);
        let created = env
            .rimz()
            .args(["worktree", "new", "feat-a"])
            .bounded_output()
            .unwrap();
        assert!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        let worktree = rimz::utils::path::normalize_path_lexical(
            &rimz::worktree::worktree_path(&env.project_root, &Default::default(), "feat-a")
                .unwrap(),
        );
        crate::common::trust_claude_project(&env, &worktree);
        let lane = crate::common::wait::stamped_lane(&env, &worktree, "review");
        assert_eq!(lane.name().map(rimz::ids::LaneName::as_str), Some("review"));
        let fixture = Fixture::at_cwd(
            env,
            worktree.clone(),
            LaunchParams {
                profile: Some("forge.coder".into()),
                team: Some("forge".into()),
                role: Some("coder".into()),
                lane: Some(lane.clone()),
                ..Default::default()
            },
            false,
            None,
            "claude",
        );
        write_definition(
            &fixture.env,
            "teams",
            "forge",
            "description: Forge team\nleader: coder\nstages: [Plan, Build]\nroles:\n  - role: coder\n    profile: worker\n    effort: high\n    owns: [Build]\n  - role: reviewer\n    profile: worker\n    owns: [Plan]",
            "Team instructions.",
        );
        let output = fixture.output("@bright-otter");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(
            !stderr.contains("without team prompt") && !stderr.contains("team `forge`"),
            "{stderr}"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("resumed claude:{NAME} ({SESSION})\n")
        );
        let trace = fixture.trace();
        let tab_name = trace
            .lines()
            .filter_map(|line| {
                let cols: Vec<&str> = line.split('\t').collect();
                cols.windows(2)
                    .any(|pair| pair == ["action", "new-tab"])
                    .then(|| {
                        cols.windows(2)
                            .find_map(|pair| (pair[0] == "--name").then_some(pair[1]))
                    })
                    .flatten()
            })
            .next_back();
        assert_eq!(tab_name, Some("#review"), "{trace}");
        let layout = fixture.layout();
        let (pane, _) = resumed_pane(&layout).expect("resumed pane");
        assert_eq!(
            pane.get("cwd").and_then(|entry| entry.value().as_string()),
            worktree.to_str()
        );
        let request = fixture.request();
        assert!(matches!(
            request.action,
            ExecAction::Resume { ref session_id, .. } if session_id == SESSION
        ));
        assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
        assert_eq!(request.identity.params.role.as_deref(), Some("coder"));
        assert_eq!(request.identity.params.effort.as_deref(), Some("high"));
        assert_eq!(request.identity.params.lane.as_ref(), Some(&lane));
        assert!(request.team_prompt.is_some());
        assert!(worktree.join(".rimz/team").is_symlink());
    }

    #[test]
    fn closed_worktree_lane_team_seat_reopens_by_exact_session_and_rejoins_cohort() {
        if crate::common::git::git_missing() {
            return;
        }
        let env = Env::new();
        crate::common::git::init_repo(&env.project_root);
        env.record(&env.project_root);
        let created = env
            .rimz()
            .args(["worktree", "new", "feat-a"])
            .bounded_output()
            .unwrap();
        assert!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        let worktree = rimz::utils::path::normalize_path_lexical(
            &rimz::worktree::worktree_path(&env.project_root, &Default::default(), "feat-a")
                .unwrap(),
        );
        crate::common::trust_claude_project(&env, &worktree);
        let lane = rimz::worktree::own_lane(&env.project_root, &worktree);
        assert_eq!(lane.name(), None);
        assert_eq!(
            lane.pin_name().as_ref().map(rimz::ids::LaneName::as_str),
            Some("feat-a")
        );
        assert_eq!(lane.routing_name().as_str(), "feat-a");
        let fixture = Fixture::at_cwd(
            env,
            worktree.clone(),
            LaunchParams {
                profile: Some("forge.coder".into()),
                team: Some("forge".into()),
                role: Some("coder".into()),
                lane: Some(lane.clone()),
                ..Default::default()
            },
            false,
            None,
            "claude",
        );
        write_definition(
            &fixture.env,
            "teams",
            "forge",
            "description: Forge team\nleader: coder\nstages: [Plan, Build]\nroles:\n  - role: coder\n    profile: worker\n    effort: high\n    owns: [Build]\n  - role: reviewer\n    profile: worker\n    owns: [Plan]",
            "Team instructions.",
        );
        let store = fixture.env.store();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let live_owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "live-reviewer",
        );
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id,
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "live-reviewer".into(),
                    launch_id: Some("live-reviewer-launch".into()),
                    agent_name: "keen-larch".into(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        profile: Some("forge.reviewer".into()),
                        team: Some("forge".into()),
                        role: Some("reviewer".into()),
                        lane: Some(lane.clone()),
                        mode: Some(PermissionMode::Auto),
                        isolation: Some(rimz::config::Isolation::Host),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_7")),
                    runtime_owner: Some(live_owner),
                    worktree_path: Some(worktree.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();

        let output = fixture.output(&format!("@{SESSION}"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(
            !stderr.contains("without team prompt") && !stderr.contains("team `forge`"),
            "{stderr}"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("resumed claude:{NAME} ({SESSION})\n")
        );
        let trace = fixture.trace();
        let tab_name = trace
            .lines()
            .filter_map(|line| {
                let cols: Vec<&str> = line.split('\t').collect();
                cols.windows(2)
                    .any(|pair| pair == ["action", "new-tab"])
                    .then(|| {
                        cols.windows(2)
                            .find_map(|pair| (pair[0] == "--name").then_some(pair[1]))
                    })
                    .flatten()
            })
            .next_back();
        assert_eq!(tab_name, Some("#feat-a"), "{trace}");
        let layout = fixture.layout();
        let (pane, _) = resumed_pane(&layout).expect("resumed pane");
        assert_eq!(
            pane.get("cwd").and_then(|entry| entry.value().as_string()),
            worktree.to_str()
        );
        let request = fixture.request();
        assert!(matches!(
            request.action,
            ExecAction::Resume { ref session_id, .. } if session_id == SESSION
        ));
        assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
        assert_eq!(request.identity.params.role.as_deref(), Some("coder"));
        assert_eq!(request.identity.params.effort.as_deref(), Some("high"));
        assert_eq!(request.identity.params.lane.as_ref(), Some(&lane));
        assert!(request.team_prompt.is_some());
        assert!(worktree.join(".rimz/team").is_symlink());
    }

    #[test]
    fn bare_recorded_team_member_reopens_by_session_id() {
        let fixture = Fixture::new(
            LaunchParams {
                team: Some("forge".into()),
                role: Some("coder".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &fixture.env,
            "teams",
            "forge",
            "description: Forge team\nleader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: worker\n    owns: [Build]",
            "Team instructions.",
        );
        fixture.record_uuid();
        for reference in [format!("@{UUID}"), UUID.to_owned()] {
            std::fs::write(&fixture.trace, "").unwrap();
            let output = fixture.output(&reference);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{reference}: {stderr}");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                format!("resumed claude:uuid-fox ({UUID})\n")
            );
            let request = fixture.request();
            assert!(matches!(
                request.action,
                ExecAction::Resume { ref session_id, .. } if session_id == UUID
            ));
            assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
            assert_eq!(request.identity.params.role.as_deref(), Some("coder"));
            assert!(request.team_prompt.is_some());
        }
    }

    #[test]
    fn team_member_resume_keeps_exact_session_over_newer_same_role_in_another_lane() {
        let fixture = Fixture::new(
            LaunchParams {
                team: Some("forge".into()),
                role: Some("coder".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &fixture.env,
            "teams",
            "forge",
            "description: Forge team\nleader: coder\nstages: [Build]\nroles:\n  - role: coder\n    profile: worker\n    owns: [Build]",
            "Team instructions.",
        );
        let store = fixture.env.store();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let other_cwd = fixture.env.project_root.join("other-checkout");
        std::fs::create_dir_all(&other_cwd).unwrap();
        let other_transcript = other_cwd.join("newer.jsonl");
        std::fs::write(&other_transcript, "{}\n").unwrap();
        let other_lane = crate::common::wait::stamped_lane(&fixture.env, &other_cwd, "other");
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "newer-other-session".into(),
                    launch_id: Some("newer-launch".into()),
                    agent_name: "newer-fox".into(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        profile: Some("worker".into()),
                        team: Some("forge".into()),
                        role: Some("coder".into()),
                        lane: Some(other_lane),
                        mode: Some(PermissionMode::Auto),
                        isolation: Some(rimz::config::Isolation::Host),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_8")),
                    runtime_owner: None,
                    worktree_path: Some(other_cwd.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        let mut ended = AgentLifecycleObservation::new(
            Some("newer-other-session".into()),
            LifecycleSignal::Ended,
        );
        ended.transcript_path = Some(other_transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &ended,
            ))
            .unwrap();

        let output = fixture.output("@bright-otter");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("resumed claude:{NAME} ({SESSION})\n")
        );
        let request = fixture.request();
        assert!(matches!(
            request.action,
            ExecAction::Resume { ref session_id, .. } if session_id == SESSION
        ));
        assert_eq!(
            request
                .identity
                .params
                .lane
                .as_ref()
                .map(|lane| lane.routing_name().as_str().to_owned())
                .as_deref(),
            Some("saved")
        );
    }

    #[test]
    fn team_member_resume_refuses_when_same_role_is_live_in_same_team_instance() {
        let fixture = Fixture::new(
            LaunchParams {
                team: Some("forge".into()),
                role: Some("coder".into()),
                ..Default::default()
            },
            false,
            None,
        );
        let store = fixture.env.store();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let live_owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "live-coder",
        );
        let same_lane = crate::common::wait::stamped_lane(&fixture.env, &fixture.cwd, "saved");
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "live-coder".into(),
                    launch_id: Some("live-coder-launch".into()),
                    agent_name: "fresh-fox".into(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        profile: Some("worker".into()),
                        team: Some("forge".into()),
                        role: Some("coder".into()),
                        lane: Some(same_lane),
                        mode: Some(PermissionMode::Auto),
                        isolation: Some(rimz::config::Isolation::Host),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_7")),
                    runtime_owner: Some(live_owner),
                    worktree_path: Some(fixture.cwd.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();

        let output = fixture.output("@bright-otter");
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("claude:fresh-fox") && stderr.contains("rimz agents focus @fresh-fox"),
            "{stderr}"
        );
        fixture.assert_no_placement();
    }

    #[test]
    fn children_refuse_without_pointing_at_rimz_subagents() {
        // Provider-native child (launch_depth == None) is refused by @handle and bare id.
        let native = Fixture::new(
            LaunchParams {
                launch_depth: None,
                ..Default::default()
            },
            false,
            Some("parent-session"),
        );
        for reference in ["@bright-otter", SESSION] {
            let output = native.output(reference);
            assert_eq!(output.status.code(), Some(1));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                stderr.lines().find_map(|line| line.strip_prefix("error: ")),
                Some("@bright-otter is a provider-native subagent and cannot be reopened"),
                "{stderr}"
            );
            assert!(!stderr.contains("rimz subagents"), "{stderr}");
        }
        native.assert_no_placement();

        // Launched child whose parent is missing is refused without pointing at rimz subagents.
        let orphan = Fixture::new(
            LaunchParams {
                launch_depth: Some(1),
                ..Default::default()
            },
            false,
            Some("parent-session"),
        );
        for reference in ["@bright-otter", SESSION] {
            let output = orphan.output(reference);
            assert_eq!(output.status.code(), Some(1));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                stderr.lines().find_map(|line| line.strip_prefix("error: ")),
                Some("cannot reopen @bright-otter: parent session is gone"),
                "{stderr}"
            );
            assert!(!stderr.contains("rimz subagents"), "{stderr}");
        }
        orphan.assert_no_placement();

        // `rimz agents <kind> --resume=<child>` still refuses children via
        // validate_recorded_resume.
        let provider_refusal = orphan
            .command_args(&["claude", &format!("--resume={SESSION}")])
            .bounded_output()
            .unwrap();
        assert_eq!(provider_refusal.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&provider_refusal.stderr);
        assert_eq!(
            stderr.lines().find_map(|line| line.strip_prefix("error: ")),
            Some(
                "@bright-otter is a child session; reopen it with `rimz agents resume @bright-otter`"
            ),
            "{stderr}"
        );
        assert!(!stderr.contains("rimz subagents"), "{stderr}");
    }

    #[test]
    fn launched_child_resume_refuses_posture_flags() {
        let fixture = Fixture::new(
            LaunchParams {
                launch_depth: Some(1),
                ..Default::default()
            },
            false,
            Some("parent-session"),
        );
        let output = fixture
            .command_args(&["resume", "@bright-otter", "--model", "opus"])
            .bounded_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&output.stderr);
        let first = stderr
            .lines()
            .find_map(|line| line.strip_prefix("error: "))
            .unwrap_or("");
        assert!(
            first.contains("posture") && first.contains("@bright-otter"),
            "{stderr}"
        );
        assert!(!stderr.contains("rimz subagents"), "{stderr}");
        fixture.assert_no_placement();
    }

    #[test]
    fn live_launched_child_is_focused_or_skipped_under_bg_and_agent_caller() {
        // Use a live non-ancestor process as the child's runtime owner so a plain human
        // invocation is not classified as an agent caller via process ancestry.
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let dummy = ChildGuard(
            Command::new("sleep")
                .arg("30")
                .spawn()
                .expect("spawn sleep"),
        );
        let dummy_pid = dummy.0.id();
        let fixture = Fixture::new(
            LaunchParams {
                launch_depth: Some(1),
                ..Default::default()
            },
            false,
            Some("parent-session"),
        );
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let mut live_obs =
            AgentLifecycleObservation::new(Some(SESSION.into()), LifecycleSignal::Registered);
        live_obs.launch_id = Some("saved-launch".into());
        live_obs.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            SESSION,
            dummy_pid,
            rimz::proc::process_start_token(dummy_pid),
        ));
        fixture
            .env
            .store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &fixture.kind,
                "rimz.agent-resumed",
                &live_obs,
            ))
            .unwrap();

        // Human call focuses the live child pane instead of refusing or opening a second pane.
        let focused = fixture.output("@bright-otter");
        assert!(
            focused.status.success(),
            "{}",
            String::from_utf8_lossy(&focused.stderr)
        );
        assert!(
            fixture
                .trace()
                .contains("action\tfocus-pane-id\tterminal_2"),
            "{}",
            fixture.trace()
        );
        assert!(!fixture.trace().contains("action\tnew-tab"));
        assert!(!fixture.trace().contains("action\tnew-pane"));

        // --bg takes no focus.
        std::fs::write(&fixture.trace, "").unwrap();
        let bg = fixture
            .command_args(&["resume", "@bright-otter", "--bg"])
            .bounded_output()
            .unwrap();
        assert!(
            bg.status.success(),
            "{}",
            String::from_utf8_lossy(&bg.stderr)
        );
        assert!(
            !fixture.trace().contains("focus-pane-id"),
            "--bg must take no focus: {}",
            fixture.trace()
        );

        // Agent caller takes no focus.
        std::fs::write(&fixture.trace, "").unwrap();
        let agent_call = fixture
            .command("@bright-otter")
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_LAUNCH_ID", "saved-launch")
            .env("RIMZ_PANE_ID", "zellij:terminal_2")
            .bounded_output()
            .unwrap();
        assert!(
            agent_call.status.success(),
            "{}",
            String::from_utf8_lossy(&agent_call.stderr)
        );
        assert!(
            !fixture.trace().contains("focus-pane-id"),
            "agent caller must take no focus: {}",
            fixture.trace()
        );
    }

    #[test]
    fn ended_peer_resumes_with_recorded_ancestry_without_reconnecting_the_run() {
        let launched_by = rimz::agents::LaunchedBy {
            kind: AgentKind::new_unchecked("codex"),
            agent_id: "original-launcher".into(),
        };
        let fixture = Fixture::new(
            LaunchParams {
                launch_depth: Some(3),
                launched_by: Some(Box::new(launched_by.clone())),
                ..Default::default()
            },
            false,
            None,
        );
        let output = fixture.output("@bright-otter");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "resumed claude:bright-otter (saved-session)\n"
        );
        let trace = fixture.trace();
        let layout: String = serde_json::from_str(
            trace
                .lines()
                .find_map(|line| line.strip_prefix("layout-json\t"))
                .unwrap(),
        )
        .unwrap();
        let layout: kdl::KdlDocument = layout.parse().unwrap();
        let (_, argv) = resumed_pane(&layout).unwrap();
        let request = super::decode_exec_request(&argv);
        assert_eq!(request.kind.as_str(), "claude");
        assert!(
            matches!(&request.action, ExecAction::Resume { session_id, .. } if session_id == SESSION)
        );
        assert_eq!(request.identity.params.launch_depth, Some(3));
        assert_eq!(
            request.identity.params.launched_by.as_deref(),
            Some(&launched_by)
        );
        assert!(request.identity.params.parent_agent_id.is_none());
        assert!(request.run_id.is_none());
    }

    #[test]
    fn fresh_with_an_agent_reference_is_a_usage_error() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture
            .command("@bright-otter")
            .arg("--fresh")
            .bounded_output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn background_resume_in_the_saved_directory_splits_without_focus() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let output = fixture
            .command("@bright-otter")
            .current_dir(&fixture.cwd)
            .env("ZELLIJ_PANE_ID", "2")
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .arg("--bg")
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let trace = fixture.trace();
        assert!(!trace.contains("action\tnew-tab"), "{trace}");
        assert!(
            trace
                .lines()
                .any(|line| line.contains("action\tnew-pane") && line.contains("\t--no-focus")),
            "{trace}"
        );
    }

    #[test]
    fn in_place_resume_returns_without_an_idle_shell() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let marker = fixture.env.home_root.join("idle-shell");
        let output = fixture
            .command("@bright-otter")
            .current_dir(&fixture.cwd)
            .env("ZELLIJ_PANE_ID", "2")
            .env("RIMZ_TEST_IDLE_SHELL_MARKER", &marker)
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !marker.exists(),
            "in-place resume must return to the existing shell"
        );
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("resumed claude:bright-otter (saved-session)")
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("rimz agents resume @bright-otter")
        );
        let trace = fixture.trace();
        assert!(
            !trace.contains("action\tnew-tab") && !trace.contains("action\tnew-pane"),
            "{trace}"
        );
    }

    #[test]
    fn flag_resume_announces_before_new_tab_and_same_pane_takeover() {
        for same_pane in [false, true] {
            let fixture = Fixture::new(LaunchParams::default(), false, None);
            let output = fixture
                .command_args(&["worker", "--continue"])
                .current_dir(if same_pane {
                    &fixture.cwd
                } else {
                    &fixture.env.project_root
                })
                .env("ZELLIJ_PANE_ID", "2")
                .bounded_output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.starts_with(
                    "resuming worker in #saved\nresumed claude:bright-otter (saved-session)\n"
                ),
                "{stdout}"
            );
            assert_eq!(fixture.trace().contains("action\tnew-tab"), !same_pane);
            if same_pane {
                assert!(!fixture.trace().contains("action\tnew-pane"));
            }
        }
    }

    /// A loop fire's `--continue` resumes the saved agent stamped with the new fire and its
    /// booking chain, as a fresh launch is: the resumed row's earlier stamps do not stand.
    #[test]
    fn a_fire_resume_carries_the_new_fires_stamps() {
        let earlier = rimz::ids::FireId::new(&rimz::ids::TaskId::new());
        let fixture = Fixture::new(
            LaunchParams {
                loop_fire: Some(earlier),
                ..LaunchParams::default()
            },
            false,
            None,
        );
        let fire = rimz::ids::FireId::new(&rimz::ids::TaskId::new());
        let booker = rimz::agents::LaunchedBy {
            kind: rimz::ids::AgentKind::new_unchecked("claude"),
            agent_id: "booker".into(),
        };
        let output = fixture
            .command_args(&["worker", "--continue"])
            .current_dir(&fixture.env.project_root)
            .env("ZELLIJ_PANE_ID", "2")
            .env("RIMZ_LOOP_FIRE", fire.as_str())
            .env("RIMZ_LOOP_TASK", "nightly")
            .env(
                "RIMZ_LOOP_BOOKED_BY",
                serde_json::to_string(&[&booker]).unwrap(),
            )
            .bounded_output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let params = fixture.request().identity.params;
        assert_eq!(params.loop_fire, Some(fire));
        assert_eq!(params.loop_booked_by, vec![booker]);
    }

    #[test]
    fn continue_keeps_pi_fast_and_reports_the_tool_notice_once() {
        let env = Env::new();
        let cwd = env.project_root.join("checkout");
        let fixture = Fixture::at_cwd(env, cwd, LaunchParams::default(), false, None, "pi");
        write_definition(
            &fixture.env,
            "agents",
            "worker",
            "description: Worker\nharness: pi\nmodel: sonnet\ntools: [WebSearch]",
            "Work.",
        );
        let output = fixture
            .command_args(&["worker", "--continue", "--fast"])
            .env("ZELLIJ_PANE_ID", "2")
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(!stderr.contains("fast is unsupported"), "{stderr}");
        assert_eq!(
            stderr
                .matches("warning: profile `worker` drops tools on pi: WebSearch")
                .count(),
            1,
            "{stderr}"
        );
        let params = fixture.request().identity.params;
        assert_eq!(params.fast, Some(true));
        assert_eq!(params.record.unwrap().fast, Some(true));
    }

    #[test]
    fn restart_reports_notices_from_the_current_definition() {
        let env = Env::new();
        let cwd = env.project_root.join("checkout");
        let fixture = Fixture::at_cwd(env, cwd, LaunchParams::default(), true, None, "pi");
        write_definition(
            &fixture.env,
            "agents",
            "worker",
            "description: Worker\nharness: pi\nmodel: sonnet\ntools: [WebSearch]",
            "Work.",
        );
        let output = fixture
            .command_args(&["restart", &format!("@{NAME}")])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert_eq!(
            stderr
                .matches("warning: profile `worker` drops tools on pi: WebSearch")
                .count(),
            1,
            "{stderr}"
        );
    }

    #[test]
    fn missing_conversation_and_worktree_use_planner_skip_labels() {
        for gone in [false, true] {
            let fixture = Fixture::new(LaunchParams::default(), false, None);
            if gone {
                std::fs::remove_dir_all(&fixture.cwd).unwrap();
            } else {
                std::fs::remove_file(&fixture.transcript).unwrap();
            }
            let output = fixture.output("@bright-otter");
            assert_eq!(output.status.code(), Some(1));
            let stderr = String::from_utf8_lossy(&output.stderr);
            let label = if gone {
                "worktree gone"
            } else {
                "no saved conversation"
            };
            assert!(
                stderr.contains(&format!("cannot resume @bright-otter: {label}")),
                "{stderr}"
            );
            if gone {
                assert!(fixture.env.store().read_events().unwrap().iter().any(|event| matches!(event.kind(), rimz::store::event::EventKind::AgentLifecycle(payload) if payload.event_name.as_deref() == Some("rimz.worktree-gone"))));
            }
        }
    }

    fn all_exec_requests(trace: &str) -> Vec<ExecRequest> {
        fn collect(document: &kdl::KdlDocument, out: &mut Vec<ExecRequest>) {
            for node in document.nodes() {
                if node.name().value() == "pane"
                    && let Some(args) = node.children().and_then(|children| children.get("args"))
                {
                    let argv: Vec<String> = args
                        .entries()
                        .iter()
                        .map(|entry| entry.value().as_string().unwrap().to_owned())
                        .collect();
                    if argv.iter().any(|arg| arg == "--request-file") {
                        out.push(super::decode_exec_request(&argv));
                    }
                }
                if let Some(children) = node.children() {
                    collect(children, out);
                }
            }
        }
        let layout: String = serde_json::from_str(
            trace
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix("layout-json\t"))
                .expect("layout-json line in zellij trace"),
        )
        .unwrap();
        let document: kdl::KdlDocument = layout.parse().unwrap();
        let mut requests = Vec::new();
        collect(&document, &mut requests);
        requests
    }

    fn setup_claude_accounts(fixture: &Fixture) -> rimz::ids::LoginName {
        let work_home = fixture.env.home_root.join("claude-work");
        let apart_home = fixture.env.home_root.join("claude-apart");
        for home in [&work_home, &apart_home] {
            std::fs::create_dir_all(home).unwrap();
            let out = fixture
                .env
                .rimz()
                .args(["hooks", "install", "claude"])
                .env("CLAUDE_CONFIG_DIR", home)
                .bounded_output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let trust = serde_json::json!({
                "projects": {
                    fixture.cwd.to_str().unwrap(): { "hasTrustDialogAccepted": true },
                    fixture.env.project_root.to_str().unwrap(): { "hasTrustDialogAccepted": true },
                }
            });
            std::fs::write(
                home.join(".claude.json"),
                serde_json::to_vec(&trust).unwrap(),
            )
            .unwrap();
        }
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            format!(
                "[agents]\nisolation = 'host'\n\
                 [accounts.claude.work]\nhome = '{}'\n\
                 [accounts.claude.apart]\nhome = '{}'\nhistory = 'standalone'\n",
                work_home.display(),
                apart_home.display(),
            ),
        )
        .unwrap();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let room_broken: rimz::ids::LoginName = "room-broken".parse().unwrap();
        fixture
            .env
            .store()
            .switch_room_login(
                &workspace,
                &AgentKind::new_unchecked("claude"),
                &room_broken,
            )
            .unwrap();
        room_broken
    }

    #[test]
    fn resume_ref_account_moves_within_pool_refuses_cross_pool_and_leaves_room_alone() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let room_broken = setup_claude_accounts(&fixture);
        let store = fixture.env.store();
        let claude = AgentKind::new_unchecked("claude");

        // Cross-pool standalone and undeclared accounts refuse before any placement or store write.
        let events_before = store.read_events().unwrap().len();
        for (account, expected) in [
            ("apart", "keeps its history apart"),
            ("ghost", "unknown claude account `ghost`"),
        ] {
            let output = fixture
                .command_args(&["resume", "@bright-otter", "--account", account])
                .bounded_output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{account}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(expected), "{account}: {stderr}");
            fixture.assert_no_placement();
            assert_eq!(store.read_events().unwrap().len(), events_before);
        }

        // Same-pool move succeeds on `work`, without reading or mutating the room pin,
        // confirming the account on stdout across both NewTab and split-pane placements.
        let ok = fixture
            .command_args(&["resume", "@bright-otter", "--account", "work"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&ok.stderr);
        assert!(ok.status.success(), "{stderr}");
        assert!(!stderr.contains("room-broken"), "{stderr}");
        let stdout = String::from_utf8_lossy(&ok.stdout);
        assert_eq!(
            stdout,
            format!("resumed claude:{NAME} ({SESSION}); on account `work`\n"),
            "{stdout}"
        );
        let req = fixture.request();
        assert_eq!(
            req.identity.params.login.as_ref().map(|l| l.as_str()),
            Some("work")
        );
        assert!(matches!(
            req.action,
            ExecAction::Resume { ref session_id, .. } if session_id == SESSION
        ));
        let pins = rimz::workspace::record::read(&store.paths().workspace_record)
            .unwrap()
            .pins;
        assert_eq!(pins.get(&claude), Some(&room_broken));

        // Non-NewTab placement (`--bg` in the saved cwd splits a pane) confirms the same suffix.
        std::fs::write(&fixture.trace, "").unwrap();
        let split_ok = fixture
            .command_args(&["resume", "@bright-otter", "--account", "work", "--bg"])
            .current_dir(&fixture.cwd)
            .env("ZELLIJ_PANE_ID", "2")
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&split_ok.stderr);
        assert!(split_ok.status.success(), "{stderr}");
        let trace = fixture.trace();
        assert!(
            !trace.contains("action\tnew-tab") && trace.contains("action\tnew-pane"),
            "{trace}"
        );
        let stdout = String::from_utf8_lossy(&split_ok.stdout);
        assert_eq!(
            stdout,
            format!("resumed claude:{NAME} ({SESSION}); on account `work`\n"),
            "{stdout}"
        );

        // Explicit `--account default` also confirms the account; flagless resume prints no suffix.
        std::fs::write(&fixture.trace, "").unwrap();
        let explicit_default = fixture
            .command_args(&["resume", "@bright-otter", "--account", "default"])
            .bounded_output()
            .unwrap();
        assert!(
            explicit_default.status.success(),
            "{}",
            String::from_utf8_lossy(&explicit_default.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&explicit_default.stdout),
            format!("resumed claude:{NAME} ({SESSION}); on account `default`\n")
        );

        std::fs::write(&fixture.trace, "").unwrap();
        let flagless = fixture
            .command_args(&["resume", "@bright-otter"])
            .bounded_output()
            .unwrap();
        assert!(
            flagless.status.success(),
            "{}",
            String::from_utf8_lossy(&flagless.stderr)
        );
        let flagless_stdout = String::from_utf8_lossy(&flagless.stdout);
        assert_eq!(
            flagless_stdout,
            format!("resumed claude:{NAME} ({SESSION})\n"),
            "{flagless_stdout}"
        );

        // Lane scopes and bare UUIDs refuse --account with exit 2 pointing at the two forms.
        std::fs::write(&fixture.trace, "").unwrap();
        fixture.record_uuid();
        for argv in [
            vec!["resume", "--account", "work"],
            vec!["resume", "#saved", "--account", "work"],
            vec!["resume", "-w", "saved", "--account", "work"],
            vec!["resume", UUID, "--account", "work"],
        ] {
            let output = fixture.command_args(&argv).bounded_output().unwrap();
            assert_eq!(output.status.code(), Some(2), "{argv:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("rimz agents resume @<ref> --account <name>")
                    && stderr.contains("rimz agents <spec> --continue --account <name>")
                    && !stderr.contains("rimz teams resume"),
                "{argv:?}: {stderr}"
            );
            fixture.assert_no_placement();
        }
        // Provider --resume (with or without an id) conflicts with --account in clap.
        for argv in [
            vec!["claude", "--resume=saved-session", "--account", "work"],
            vec!["claude", "--resume", "--account", "work"],
        ] {
            let output = fixture.command_args(&argv).bounded_output().unwrap();
            assert_eq!(output.status.code(), Some(2), "{argv:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("cannot be used with")
                    && stderr.contains("--account")
                    && stderr.contains("--resume"),
                "{argv:?}: {stderr}"
            );
            fixture.assert_no_placement();
        }

        let team_fixture = Fixture::new(
            LaunchParams {
                team: Some("forge".into()),
                role: Some("coder".into()),
                ..Default::default()
            },
            false,
            None,
        );
        setup_claude_accounts(&team_fixture);
        let team_ok = team_fixture
            .command_args(&["resume", "@bright-otter", "--account", "work"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&team_ok.stderr);
        assert!(team_ok.status.success(), "{stderr}");
        assert_eq!(
            String::from_utf8_lossy(&team_ok.stdout),
            format!("resumed claude:{NAME} ({SESSION}); on account `work`\n")
        );
        let team_req = team_fixture.request();
        assert_eq!(
            team_req.identity.params.login.as_ref().map(|l| l.as_str()),
            Some("work")
        );
        assert_eq!(team_req.identity.params.team.as_deref(), Some("forge"));
        assert_eq!(team_req.identity.params.role.as_deref(), Some("coder"));
    }

    #[test]
    fn continue_account_moves_resumed_seats_pins_refills_refuses_cross_pool_and_multi_provider() {
        let fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        let room_broken = setup_claude_accounts(&fixture);
        let store = fixture.env.store();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let claude = AgentKind::new_unchecked("claude");
        write_definition(
            &fixture.env,
            "agents",
            "codex-worker",
            "description: Codex worker\nharness: codex\nmode: ask\ntools: []",
            "Code.",
        );
        write_definition(
            &fixture.env,
            "teams",
            "pair",
            "description: Single-provider pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - role: planner\n    profile: worker\n    owns: [Plan]\n  - role: coder\n    profile: worker\n    owns: [Build]",
            "Pair.",
        );
        write_definition(
            &fixture.env,
            "teams",
            "forge",
            "description: Multi-provider forge\nleader: planner\nstages: [Plan, Build]\nroles:\n  - role: planner\n    profile: worker\n    owns: [Plan]\n  - role: coder\n    profile: codex-worker\n    owns: [Build]",
            "Forge.",
        );

        // Cross-pool standalone target refuses before any placement or store event write.
        let events_before = store.read_events().unwrap().len();
        let cross_pool = fixture
            .command_args(&["pair", "--continue", "--account", "apart"])
            .bounded_output()
            .unwrap();
        assert_eq!(cross_pool.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&cross_pool.stderr);
        assert!(stderr.contains("keeps its history apart"), "{stderr}");
        fixture.assert_no_placement();
        assert_eq!(store.read_events().unwrap().len(), events_before);

        // Same-pool move reopens `planner` on `work` AND pins fresh refill `coder` on `work`,
        // leaving the room pin untouched, and confirms the account on each seat's receipt line.
        let ok = fixture
            .command_args(&["pair", "--continue", "--account", "work"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&ok.stderr);
        assert!(ok.status.success(), "{stderr}");
        assert!(!stderr.contains("room-broken"), "{stderr}");
        let stdout = String::from_utf8_lossy(&ok.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(
            lines.first().copied(),
            Some("resuming pair in #saved"),
            "{stdout}"
        );
        assert_eq!(
            lines.get(1).copied(),
            Some("resumed claude:bright-otter (saved-session); on account `work`"),
            "{stdout}"
        );
        assert!(
            lines.get(2).is_some_and(|line| {
                line.starts_with("started fresh ") && line.ends_with("; on account `work`")
            }),
            "{stdout}"
        );
        assert!(
            lines[3..].iter().all(|line| !line.contains("on account")),
            "{stdout}"
        );
        let requests = all_exec_requests(&fixture.trace());
        assert_eq!(requests.len(), 2, "{requests:?}");
        let resumed = requests
            .iter()
            .find(|req| matches!(req.action, ExecAction::Resume { .. }))
            .expect("resumed planner seat");
        let fresh = requests
            .iter()
            .find(|req| matches!(req.action, ExecAction::Launch { .. }))
            .expect("fresh refill coder seat");
        assert_eq!(
            resumed.identity.params.login.as_ref().map(|l| l.as_str()),
            Some("work")
        );
        assert_eq!(
            fresh.identity.params.login.as_ref().map(|l| l.as_str()),
            Some("work")
        );
        let pins = rimz::workspace::record::read(&store.paths().workspace_record)
            .unwrap()
            .pins;
        assert_eq!(pins.get(&claude), Some(&room_broken));

        // Seed a closed `forge.planner` seat and verify multi-provider `forge --continue --account`
        // refuses with the fresh-launch refusal while single-role `forge.planner --continue
        // --account` succeeds.
        std::fs::write(&fixture.trace, "").unwrap();
        let mut forge_launch = store
            .read_events()
            .unwrap()
            .into_iter()
            .find_map(|event| match event.kind() {
                rimz::store::event::EventKind::AgentLaunch(payload)
                    if payload.agent_id.as_str() == SESSION =>
                {
                    Some(payload)
                }
                _ => None,
            })
            .unwrap();
        forge_launch.agent_id = "forge-planner".into();
        forge_launch.launch_id = Some("forge-launch".into());
        forge_launch.agent_name = "forge-lead".into();
        forge_launch.launch.team = Some("forge".into());
        forge_launch.launch.role = Some("planner".into());
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &claude,
                forge_launch,
            ))
            .unwrap();
        let mut forge_end =
            AgentLifecycleObservation::new(Some("forge-planner".into()), LifecycleSignal::Ended);
        forge_end.transcript_path = Some(fixture.transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &forge_end,
            ))
            .unwrap();

        let multi = fixture
            .command_args(&["forge", "--continue", "--account", "work"])
            .bounded_output()
            .unwrap();
        assert_eq!(multi.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&multi.stderr);
        assert!(
            stderr.contains(concat!(
                "--account names one provider's account, but this layout launches claude, codex; ",
                "launch each provider's cells separately, or switch the room with `rimz accounts use`"
            )),
            "{stderr}"
        );
        fixture.assert_no_placement();

        let single_role = fixture
            .command_args(&["forge.planner", "--continue", "--account", "work"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&single_role.stderr);
        assert!(single_role.status.success(), "{stderr}");
        let single_stdout = String::from_utf8_lossy(&single_role.stdout);
        assert!(
            single_stdout
                .lines()
                .any(|line| line == "resumed claude:forge-lead (forge-planner); on account `work`"),
            "{single_stdout}"
        );
        let req = fixture.request();
        assert_eq!(
            req.identity.params.login.as_ref().map(|l| l.as_str()),
            Some("work")
        );
        let pins = rimz::workspace::record::read(&store.paths().workspace_record)
            .unwrap()
            .pins;
        assert_eq!(pins.get(&claude), Some(&room_broken));

        // Without `--account`, neither resumed seats nor fresh refills carry the account suffix.
        std::fs::write(&fixture.trace, "").unwrap();
        let flagless_role = fixture
            .command_args(&["forge.planner", "--continue"])
            .bounded_output()
            .unwrap();
        assert!(
            flagless_role.status.success(),
            "{}",
            String::from_utf8_lossy(&flagless_role.stderr)
        );
        let flagless_role_stdout = String::from_utf8_lossy(&flagless_role.stdout);
        assert!(
            flagless_role_stdout
                .lines()
                .any(|line| line == "resumed claude:forge-lead (forge-planner)"),
            "{flagless_role_stdout}"
        );
        assert!(
            !flagless_role_stdout.contains("on account"),
            "{flagless_role_stdout}"
        );

        let work_login: rimz::ids::LoginName = "work".parse().unwrap();
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        store
            .switch_room_login(&workspace, &claude, &work_login)
            .unwrap();
        std::fs::write(&fixture.trace, "").unwrap();
        let flagless_pair = fixture
            .command_args(&["pair", "--continue"])
            .bounded_output()
            .unwrap();
        assert!(
            flagless_pair.status.success(),
            "{}",
            String::from_utf8_lossy(&flagless_pair.stderr)
        );
        let flagless_pair_stdout = String::from_utf8_lossy(&flagless_pair.stdout);
        assert!(
            flagless_pair_stdout
                .lines()
                .any(|line| line == "resumed claude:bright-otter (saved-session)"),
            "{flagless_pair_stdout}"
        );
        assert!(
            flagless_pair_stdout
                .lines()
                .any(|line| line.starts_with("started fresh ")),
            "{flagless_pair_stdout}"
        );
        assert!(
            !flagless_pair_stdout.contains("on account"),
            "{flagless_pair_stdout}"
        );
    }

    #[test]
    fn resume_and_continue_health_refusals_offer_account_hint_only_when_movable() {
        let fixture = Fixture::new(
            LaunchParams {
                login: Some("work".parse().unwrap()),
                ..Default::default()
            },
            false,
            None,
        );
        // `work` (shared) and `apart` (standalone) exist with NO hooks installed so health fails.
        let work_home = fixture.env.home_root.join("claude-work");
        let apart_home = fixture.env.home_root.join("claude-apart");
        std::fs::create_dir_all(&work_home).unwrap();
        std::fs::create_dir_all(&apart_home).unwrap();
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            format!(
                "[accounts.claude.work]\nhome = '{}'\n\
                 [accounts.claude.apart]\nhome = '{}'\nhistory = 'standalone'\n",
                work_home.display(),
                apart_home.display(),
            ),
        )
        .unwrap();

        // 1. `rimz agents resume @bright-otter` on broken shared `work` offers `--account <other>`.
        let shared_resume = fixture
            .command_args(&["resume", "@bright-otter"])
            .bounded_output()
            .unwrap();
        assert_eq!(shared_resume.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&shared_resume.stderr);
        assert!(
            stderr.contains("pass `--account <other>` to run it on another account"),
            "shared resume health refusal must offer --account <other>: {stderr}"
        );

        // 2. `rimz agents claude --resume=<id>` does not accept `--account` and offers none.
        let exact_resume = fixture
            .command_args(&["claude", &format!("--resume={SESSION}")])
            .bounded_output()
            .unwrap();
        assert_eq!(exact_resume.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&exact_resume.stderr);
        assert!(
            !stderr.contains("--account"),
            "--resume=<id> must not offer --account: {stderr}"
        );

        // 3. Standalone recorded session on `apart` cannot move and offers no `--account` hint.
        let standalone_fixture = Fixture::new(
            LaunchParams {
                login: Some("apart".parse().unwrap()),
                ..Default::default()
            },
            false,
            None,
        );
        let standalone_apart = standalone_fixture.env.home_root.join("claude-apart");
        let standalone_work = standalone_fixture.env.home_root.join("claude-work");
        std::fs::create_dir_all(&standalone_apart).unwrap();
        std::fs::create_dir_all(&standalone_work).unwrap();
        std::fs::write(
            standalone_fixture.env.rimz_home().join("config.toml"),
            format!(
                "[accounts.claude.work]\nhome = '{}'\n\
                 [accounts.claude.apart]\nhome = '{}'\nhistory = 'standalone'\n",
                standalone_work.display(),
                standalone_apart.display(),
            ),
        )
        .unwrap();
        let standalone_resume = standalone_fixture
            .command_args(&["resume", "@bright-otter"])
            .bounded_output()
            .unwrap();
        assert_eq!(standalone_resume.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&standalone_resume.stderr);
        assert!(
            !stderr.contains("--account"),
            "standalone resume must not offer --account: {stderr}"
        );

        // 4. Cohort `--continue`: single-provider `pair --continue` offers `--account <other>`,
        // while `teams resume pair` and multi-provider `forge --continue` offer none.
        let team_fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                login: Some("work".parse().unwrap()),
                ..Default::default()
            },
            false,
            None,
        );
        let team_work = team_fixture.env.home_root.join("claude-work");
        std::fs::create_dir_all(&team_work).unwrap();
        std::fs::write(
            team_fixture.env.rimz_home().join("config.toml"),
            format!("[accounts.claude.work]\nhome = '{}'\n", team_work.display()),
        )
        .unwrap();
        write_definition(
            &team_fixture.env,
            "agents",
            "codex-worker",
            "description: Codex worker\nharness: codex\nmode: ask\ntools: []",
            "Code.",
        );
        write_definition(
            &team_fixture.env,
            "teams",
            "pair",
            "description: Single-provider pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - role: planner\n    profile: worker\n    owns: [Plan]\n  - role: coder\n    profile: worker\n    owns: [Build]",
            "Pair.",
        );
        write_definition(
            &team_fixture.env,
            "teams",
            "forge",
            "description: Multi-provider forge\nleader: planner\nstages: [Plan, Build]\nroles:\n  - role: planner\n    profile: worker\n    owns: [Plan]\n  - role: coder\n    profile: codex-worker\n    owns: [Build]",
            "Forge.",
        );

        let single_provider_continue = team_fixture
            .command_args(&["pair", "--continue"])
            .bounded_output()
            .unwrap();
        assert_eq!(single_provider_continue.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&single_provider_continue.stderr);
        assert!(
            stderr.contains("pass `--account <other>` to run it on another account"),
            "single-provider --continue health refusal must offer --account <other>: {stderr}"
        );

        let teams_resume = team_fixture
            .teams_args(&["resume", "pair"])
            .bounded_output()
            .unwrap();
        assert_eq!(teams_resume.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&teams_resume.stderr);
        assert!(
            !stderr.contains("--account"),
            "teams resume does not accept --account and must not offer it: {stderr}"
        );

        // Multi-provider `forge --continue` refuses on `work` without offering `--account`.
        let store = team_fixture.env.store();
        let workspace = team_fixture
            .env
            .resolve_workspace(&team_fixture.env.project_root);
        let claude = AgentKind::new_unchecked("claude");
        let mut forge_launch = store
            .read_events()
            .unwrap()
            .into_iter()
            .find_map(|event| match event.kind() {
                rimz::store::event::EventKind::AgentLaunch(payload)
                    if payload.agent_id.as_str() == SESSION =>
                {
                    Some(payload)
                }
                _ => None,
            })
            .unwrap();
        forge_launch.agent_id = "forge-planner".into();
        forge_launch.launch_id = Some("forge-launch".into());
        forge_launch.agent_name = "forge-lead".into();
        forge_launch.launch.team = Some("forge".into());
        forge_launch.launch.role = Some("planner".into());
        forge_launch.launch.login = Some("work".parse().unwrap());
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &claude,
                forge_launch,
            ))
            .unwrap();
        let mut forge_end =
            AgentLifecycleObservation::new(Some("forge-planner".into()), LifecycleSignal::Ended);
        forge_end.transcript_path = Some(team_fixture.transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &forge_end,
            ))
            .unwrap();
        let multi_provider_continue = team_fixture
            .command_args(&["forge", "--continue"])
            .bounded_output()
            .unwrap();
        assert_eq!(multi_provider_continue.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&multi_provider_continue.stderr);
        assert!(
            !stderr.contains("--account"),
            "multi-provider --continue does not accept --account and must not offer it: {stderr}"
        );
    }

    #[test]
    fn launched_child_resume_account_refuses_live_child_posture_flags_and_cross_pool() {
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let dummy = ChildGuard(
            Command::new("sleep")
                .arg("30")
                .spawn()
                .expect("spawn sleep"),
        );
        let dummy_pid = dummy.0.id();

        // Live launched child refuses --account pointing at `rimz agents restart`, without
        // focusing.
        let live_fixture = Fixture::new(
            LaunchParams {
                launch_depth: Some(1),
                ..Default::default()
            },
            false,
            Some("parent-session"),
        );
        setup_claude_accounts(&live_fixture);
        let workspace = live_fixture
            .env
            .resolve_workspace(&live_fixture.env.project_root);
        let mut live_obs =
            AgentLifecycleObservation::new(Some(SESSION.into()), LifecycleSignal::Registered);
        live_obs.launch_id = Some("saved-launch".into());
        live_obs.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            SESSION,
            dummy_pid,
            rimz::proc::process_start_token(dummy_pid),
        ));
        live_fixture
            .env
            .store()
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                &live_fixture.kind,
                "rimz.agent-resumed",
                &live_obs,
            ))
            .unwrap();
        let live_refusal = live_fixture
            .command_args(&["resume", "@bright-otter", "--account", "work"])
            .bounded_output()
            .unwrap();
        assert_eq!(live_refusal.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&live_refusal.stderr);
        assert!(
            stderr.contains("still live")
                && stderr.contains("rimz agents restart @bright-otter --account work"),
            "{stderr}"
        );
        assert!(!live_fixture.trace().contains("focus-pane-id"));
        live_fixture.assert_no_placement();

        // Ended launched child with --account still refuses posture flags, and refuses cross-pool.
        let ended_fixture = Fixture::new(
            LaunchParams {
                launch_depth: Some(1),
                ..Default::default()
            },
            false,
            Some("parent-session"),
        );
        setup_claude_accounts(&ended_fixture);
        let ended_ws = ended_fixture
            .env
            .resolve_workspace(&ended_fixture.env.project_root);
        let mut parent_obs = AgentLifecycleObservation::new(
            Some("parent-session".into()),
            LifecycleSignal::Registered,
        );
        parent_obs.agent_name = Some("parent-fox".into());
        parent_obs.worktree_path = Some(ended_fixture.cwd.display().to_string());
        parent_obs.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_2"));
        parent_obs.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
            rimz::pane::RuntimeOwnerKind::Agent,
            "parent-session",
            dummy_pid,
            rimz::proc::process_start_token(dummy_pid),
        ));
        ended_fixture
            .env
            .store()
            .append_event(&EventEnvelope::agent_lifecycle(
                ended_ws.workspace_id,
                &ended_ws.session_name,
                "claude",
                "SessionStart",
                &parent_obs,
            ))
            .unwrap();

        let posture = ended_fixture
            .command_args(&[
                "resume",
                "@bright-otter",
                "--account",
                "work",
                "--model",
                "opus",
            ])
            .bounded_output()
            .unwrap();
        assert_eq!(posture.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&posture.stderr);
        assert!(stderr.contains("posture"), "{stderr}");
        ended_fixture.assert_no_placement();

        let cross_pool = ended_fixture
            .command_args(&["resume", "@bright-otter", "--account", "apart"])
            .bounded_output()
            .unwrap();
        assert_eq!(cross_pool.status.code(), Some(1));
        let stderr = String::from_utf8_lossy(&cross_pool.stderr);
        assert!(stderr.contains("keeps its history apart"), "{stderr}");
        ended_fixture.assert_no_placement();
    }

    #[cfg(unix)]
    #[test]
    fn exec_keep_held_pane_straggler_refuses_resume_and_reclaims_via_stop_by_name_and_pane() {
        let mut solo_proc = std::process::Command::new("sleep")
            .arg("347")
            .spawn()
            .expect("spawn kept solo wrapper stand-in");
        let mut child_proc = std::process::Command::new("sleep")
            .arg("347")
            .spawn()
            .expect("spawn kept child wrapper stand-in");

        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let store = fixture.env.store();

        let solo_owner = rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            SESSION,
            solo_proc.id(),
        );
        // Attach the live wrapper owner onto the ended solo session and record a completed kept
        // run.
        let mut solo_end =
            AgentLifecycleObservation::new(Some(SESSION.into()), LifecycleSignal::Ended);
        solo_end.runtime_owner = Some(solo_owner);
        solo_end.transcript_path = Some(fixture.transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &solo_end,
            ))
            .unwrap();
        let mut solo_run = rimz::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "inspect".into(),
            fixture.cwd.clone(),
        );
        solo_run.agent_id = Some(SESSION.into());
        solo_run.agent_name = Some(NAME.to_owned());
        solo_run.keep = true;
        solo_run.status = rimz::store::run::RunStatus::Completed;
        rimz::harness::run::create(store.paths(), &solo_run).unwrap();

        // Also seed an ended launched child with a kept run and a live wrapper in terminal_5.
        let child_owner = rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "kept-child-sess",
            child_proc.id(),
        );
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "kept-child-sess".into(),
                    launch_id: Some("kept-child-launch".into()),
                    agent_name: "kept-kid".into(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        profile: Some("worker".into()),
                        lane: Some(crate::common::wait::stamped_lane(
                            &fixture.env,
                            &fixture.cwd,
                            "saved",
                        )),
                        parent_agent_id: Some("parent-live".into()),
                        launch_depth: Some(1),
                        mode: Some(PermissionMode::Auto),
                        isolation: Some(rimz::config::Isolation::Host),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_5")),
                    runtime_owner: Some(child_owner.clone()),
                    worktree_path: Some(fixture.cwd.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        let mut child_end =
            AgentLifecycleObservation::new(Some("kept-child-sess".into()), LifecycleSignal::Ended);
        child_end.runtime_owner = Some(child_owner);
        child_end.transcript_path = Some(fixture.transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &child_end,
            ))
            .unwrap();
        let mut child_run = rimz::store::run::RunRecord::new(
            workspace.workspace_id.clone(),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "subtask".into(),
            fixture.cwd.clone(),
        );
        child_run.agent_id = Some("kept-child-sess".into());
        child_run.agent_name = Some("kept-kid".to_owned());
        child_run.keep = true;
        child_run.subagent = true;
        child_run.status = rimz::store::run::RunStatus::Completed;
        rimz::harness::run::create(store.paths(), &child_run).unwrap();

        seed_live_zellij_room(
            &fixture.env.runtime_paths(),
            &workspace.session_name,
            vec![
                serde_json::from_value(serde_json::json!({
                    "id": 2,
                    "tab_id": 1,
                    "pane_command": "rimz",
                    "pane_pid": solo_proc.id(),
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "id": 5,
                    "tab_id": 1,
                    "pane_command": "rimz",
                    "pane_pid": child_proc.id(),
                }))
                .unwrap(),
            ],
        );
        let panes_file = fixture.env.project_root.join("kept-panes.json");
        std::fs::write(
            &panes_file,
            serde_json::json!([
                {"id": 2, "is_plugin": false, "tab_id": 1, "title": "sh", "pane_command": "rimz"},
                {"id": 5, "is_plugin": false, "tab_id": 1, "title": "sh", "pane_command": "rimz"},
            ])
            .to_string(),
        )
        .unwrap();

        // 1. `agents resume @bright-otter` and `@kept-kid` both refuse naming `rimz agents stop`.
        let solo_resume = fixture.output("@bright-otter");
        assert!(!solo_resume.status.success(), "{solo_resume:?}");
        let solo_err = String::from_utf8_lossy(&solo_resume.stderr);
        assert!(
            solo_err.contains("rimz agents stop @bright-otter"),
            "kept solo straggler resume must name stop: {solo_err}"
        );

        let child_resume = fixture.output("@kept-kid");
        assert!(!child_resume.status.success(), "{child_resume:?}");
        let child_err = String::from_utf8_lossy(&child_resume.stderr);
        assert!(
            child_err.contains("rimz agents stop @kept-kid"),
            "kept child straggler resume must name stop: {child_err}"
        );
        fixture.assert_no_placement();

        // 2. `agents stop @bright-otter` reclaims the solo held pane.
        let stop_solo = fixture
            .command_args(&["stop", "@bright-otter"])
            .env_remove("RIMZ_TEST_ZELLIJ_LIST_PANES")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", &panes_file)
            .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "200")
            .bounded_output()
            .unwrap();
        assert!(stop_solo.status.success(), "{stop_solo:?}");
        assert!(
            solo_proc.try_wait().unwrap().is_some(),
            "kept solo wrapper must exit after stop"
        );

        // 3. `agents stop zellij:terminal_5` reclaims the child held pane by pane id.
        let stop_child = fixture
            .command_args(&["stop", "zellij:terminal_5"])
            .env_remove("RIMZ_TEST_ZELLIJ_LIST_PANES")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", &panes_file)
            .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "200")
            .bounded_output()
            .unwrap();
        assert!(stop_child.status.success(), "{stop_child:?}");
        assert!(
            child_proc.try_wait().unwrap().is_some(),
            "kept child wrapper must exit after stop by pane id"
        );

        let trace = fixture.trace();
        assert!(
            trace.contains("close-pane\t--pane-id\tterminal_2")
                && trace.contains("close-pane\t--pane-id\tterminal_5"),
            "both kept panes must be closed:\n{trace}"
        );

        let _ = solo_proc.kill();
        let _ = solo_proc.wait();
        let _ = child_proc.kill();
        let _ = child_proc.wait();
    }

    #[cfg(unix)]
    #[test]
    fn same_pid_clear_predecessor_can_resume_without_straggler_refusal() {
        let mut proc = std::process::Command::new("sleep")
            .arg("347")
            .spawn()
            .expect("spawn shared process stand-in");
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let store = fixture.env.store();

        let tagged_owner = rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "clear-successor",
            proc.id(),
        );
        let tagged_start = tagged_owner.process_start.clone().expect("start token");
        let bare_ticks = tagged_start
            .rsplit_once(':')
            .map_or(tagged_start.as_str(), |(_, ticks)| ticks)
            .to_owned();
        let bare_owner = rimz::pane::RuntimeOwner {
            process_start: Some(bare_ticks),
            ..tagged_owner.clone()
        };

        // Predecessor ended with bare start token; unended successor shares the PID with tagged
        // token.
        let mut old_end =
            AgentLifecycleObservation::new(Some(SESSION.into()), LifecycleSignal::Ended);
        old_end.runtime_owner = Some(bare_owner);
        old_end.transcript_path = Some(fixture.transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &old_end,
            ))
            .unwrap();
        let mut successor_start = AgentLifecycleObservation::new(
            Some("clear-successor".into()),
            LifecycleSignal::Registered,
        );
        successor_start.agent_name = Some("fresh-clear".into());
        successor_start.runtime_owner = Some(tagged_owner);
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionStart",
                &successor_start,
            ))
            .unwrap();

        let output = fixture.output("@bright-otter");
        assert!(
            output.status.success(),
            "same-PID /clear predecessor must resume without straggler refusal: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(fixture.trace().contains("action\tnew-tab"));
        assert!(
            proc.try_wait().unwrap().is_none(),
            "successor process must remain running"
        );

        let _ = proc.kill();
        let _ = proc.wait();
    }

    #[cfg(unix)]
    #[test]
    fn team_straggler_lifecycle_resume_refusal_mixed_and_straggler_only_stop_focus_and_resume() {
        let mut planner_proc = std::process::Command::new("sleep")
            .arg("347")
            .spawn()
            .expect("spawn planner process");
        let mut coder_proc = std::process::Command::new("sleep")
            .arg("347")
            .spawn()
            .expect("spawn mixed coder straggler process");

        let fixture = Fixture::new(
            LaunchParams {
                team: Some("forge".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &fixture.env,
            "teams",
            "forge",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - role: planner\n    profile: worker\n    owns: [Plan]\n  - role: coder\n    profile: worker\n    owns: [Build]",
            "Forge.",
        );
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let store = fixture.env.store();

        let planner_owner = rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "planner-sess",
            planner_proc.id(),
        );
        let coder_owner = rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "coder-sess",
            coder_proc.id(),
        );

        let lane_a = crate::common::wait::stamped_lane(&fixture.env, &fixture.cwd, "feat-a");
        // Seed mixed cohort `forge#feat-a`: planner is unended live, coder is an ended straggler.
        for (id, name, role, pane, owner, ended) in [
            (
                "planner-sess",
                "bright-planner",
                "planner",
                "terminal_3",
                planner_owner,
                false,
            ),
            (
                "coder-sess",
                "whole-comet",
                "coder",
                "terminal_4",
                coder_owner,
                true,
            ),
        ] {
            store
                .append_event(&EventEnvelope::agent_launched(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    &AgentKind::new_unchecked("claude"),
                    AgentLaunchPayload {
                        system_prompt_digest: None,
                        agent_id: id.into(),
                        launch_id: Some(format!("launch-{id}").into()),
                        agent_name: name.into(),
                        agent_name_explicit: true,
                        launch: LaunchParams {
                            profile: Some("worker".into()),
                            team: Some("forge".into()),
                            role: Some(role.into()),
                            lane: Some(lane_a.clone()),
                            mode: Some(PermissionMode::Auto),
                            isolation: Some(rimz::config::Isolation::Host),
                            ..Default::default()
                        },
                        state: AgentLaunchState::Bound,
                        run_id: None,
                        pane_id: Some(PaneId::from_parts(MuxName::Zellij, pane)),
                        runtime_owner: Some(owner.clone()),
                        worktree_path: Some(fixture.cwd.display().to_string()),
                        worktree_branch: None,
                        prompt: None,
                        description: None,
                    },
                ))
                .unwrap();
            let mut obs = AgentLifecycleObservation::new(
                Some(id.into()),
                if ended {
                    LifecycleSignal::Ended
                } else {
                    LifecycleSignal::Registered
                },
            );
            obs.runtime_owner = Some(owner);
            obs.transcript_path = Some(fixture.transcript.display().to_string());
            store
                .append_event(&EventEnvelope::agent_lifecycle(
                    workspace.workspace_id.clone(),
                    &workspace.session_name,
                    "claude",
                    if ended { "SessionEnd" } else { "SessionStart" },
                    &obs,
                ))
                .unwrap();
        }

        // Also seed a straggler-only cohort `forge#feat-b`: zero unended rows, one live straggler.
        let mut solo_strag_proc = std::process::Command::new("sleep")
            .arg("347")
            .spawn()
            .expect("spawn straggler-only coder process");
        let solo_strag_owner = rimz::store::runtime::process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            "solo-strag-coder",
            solo_strag_proc.id(),
        );
        let cwd_b = fixture.env.project_root.join("checkout-b");
        std::fs::create_dir_all(&cwd_b).unwrap();
        let lane_b = crate::common::wait::stamped_lane(&fixture.env, &cwd_b, "feat-b");
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: "solo-strag-coder".into(),
                    launch_id: Some("launch-solo-strag".into()),
                    agent_name: "lone-comet".into(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        profile: Some("worker".into()),
                        team: Some("forge".into()),
                        role: Some("coder".into()),
                        lane: Some(lane_b),
                        mode: Some(PermissionMode::Auto),
                        isolation: Some(rimz::config::Isolation::Host),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, "terminal_6")),
                    runtime_owner: Some(solo_strag_owner.clone()),
                    worktree_path: Some(cwd_b.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        let mut solo_strag_end =
            AgentLifecycleObservation::new(Some("solo-strag-coder".into()), LifecycleSignal::Ended);
        solo_strag_end.runtime_owner = Some(solo_strag_owner);
        solo_strag_end.transcript_path = Some(fixture.transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &solo_strag_end,
            ))
            .unwrap();

        seed_live_zellij_room(
            &fixture.env.runtime_paths(),
            &workspace.session_name,
            vec![
                serde_json::from_value(serde_json::json!({
                    "id": 3, "tab_id": 1, "pane_command": "claude", "pane_pid": planner_proc.id(),
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "id": 4, "tab_id": 1, "pane_command": "claude", "pane_pid": coder_proc.id(),
                }))
                .unwrap(),
                serde_json::from_value(serde_json::json!({
                    "id": 6, "tab_id": 2, "pane_command": "claude", "pane_pid": solo_strag_proc.id(),
                }))
                .unwrap(),
            ],
        );
        let panes_file = fixture.env.project_root.join("team-straggler-panes.json");
        std::fs::write(
            &panes_file,
            serde_json::json!([
                {"id": 3, "is_plugin": false, "tab_id": 1, "title": "sh", "pane_command": "claude"},
                {"id": 4, "is_plugin": false, "tab_id": 1, "title": "sh", "pane_command": "claude"},
                {"id": 6, "is_plugin": false, "tab_id": 2, "title": "sh", "pane_command": "claude"},
            ])
            .to_string(),
        )
        .unwrap();

        // --- Scenario A: Mixed cohort (`forge#feat-a`) ---
        // 1. `teams resume forge#feat-a` refuses naming `rimz teams stop 'forge#feat-a'`.
        let resume_mixed = fixture
            .teams_args(&["resume", "forge#feat-a"])
            .bounded_output()
            .unwrap();
        assert!(!resume_mixed.status.success(), "{resume_mixed:?}");
        let mixed_err = String::from_utf8_lossy(&resume_mixed.stderr);
        assert!(
            mixed_err.contains("still live")
                && mixed_err.contains("rimz teams stop 'forge#feat-a'"),
            "{mixed_err}"
        );

        // 2. `teams stop forge#feat-a` stops BOTH the unended planner AND the ended straggler
        //    coder.
        let stop_mixed = fixture
            .teams_args(&["stop", "forge#feat-a"])
            .env_remove("RIMZ_TEST_ZELLIJ_LIST_PANES")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", &panes_file)
            .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "200")
            .bounded_output()
            .unwrap();
        assert!(stop_mixed.status.success(), "{stop_mixed:?}");
        let stop_mixed_out = String::from_utf8_lossy(&stop_mixed.stdout);
        assert!(
            stop_mixed_out.contains("2 members"),
            "mixed stop must stop both live and straggler members:\n{stop_mixed_out}"
        );
        assert!(planner_proc.try_wait().unwrap().is_some());
        assert!(coder_proc.try_wait().unwrap().is_some());

        // 3. Subsequent `teams resume forge#feat-a` succeeds!
        let resume_mixed_ok = fixture
            .teams_args(&["resume", "forge#feat-a"])
            .bounded_output()
            .unwrap();
        assert!(
            resume_mixed_ok.status.success(),
            "resume after mixed stop must succeed: {}",
            String::from_utf8_lossy(&resume_mixed_ok.stderr)
        );
        assert!(fixture.trace().contains("action\tnew-tab"));

        // --- Scenario B: Straggler-only cohort (`forge#feat-b`) ---
        // 1. `teams resume forge#feat-b` refuses naming `rimz teams stop 'forge#feat-b'`.
        let resume_solo = fixture
            .teams_args(&["resume", "forge#feat-b"])
            .bounded_output()
            .unwrap();
        assert!(!resume_solo.status.success(), "{resume_solo:?}");
        let solo_err = String::from_utf8_lossy(&resume_solo.stderr);
        assert!(
            solo_err.contains("still live") && solo_err.contains("rimz teams stop 'forge#feat-b'"),
            "{solo_err}"
        );

        // 2. `teams focus forge#feat-b` reaches the hosted straggler pane `terminal_6`.
        let focus_solo = fixture
            .teams_args(&["focus", "forge#feat-b"])
            .env_remove("RIMZ_TEST_ZELLIJ_LIST_PANES")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", &panes_file)
            .bounded_output()
            .unwrap();
        assert!(
            focus_solo.status.success(),
            "teams focus on straggler-only cohort must succeed: {}",
            String::from_utf8_lossy(&focus_solo.stderr)
        );
        assert!(
            fixture.trace().contains("focus-pane-id\tterminal_6"),
            "teams focus must reach straggler pane terminal_6:\n{}",
            fixture.trace()
        );

        // 3. `teams stop forge#feat-b` resolves and stops the straggler-only cohort.
        let stop_solo = fixture
            .teams_args(&["stop", "forge#feat-b"])
            .env_remove("RIMZ_TEST_ZELLIJ_LIST_PANES")
            .env("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE", &panes_file)
            .env("RIMZ_TEST_STOP_OWNER_EXIT_MS", "200")
            .bounded_output()
            .unwrap();
        assert!(stop_solo.status.success(), "{stop_solo:?}");
        assert!(solo_strag_proc.try_wait().unwrap().is_some());

        // 4. Subsequent `teams resume forge#feat-b` succeeds!
        let resume_solo_ok = fixture
            .teams_args(&["resume", "forge#feat-b"])
            .bounded_output()
            .unwrap();
        assert!(
            resume_solo_ok.status.success(),
            "resume after straggler-only stop must succeed: {}",
            String::from_utf8_lossy(&resume_solo_ok.stderr)
        );

        let _ = planner_proc.kill();
        let _ = planner_proc.wait();
        let _ = coder_proc.kill();
        let _ = coder_proc.wait();
        let _ = solo_strag_proc.kill();
        let _ = solo_strag_proc.wait();
    }

    fn install_named_claude_accounts(fixture: &Fixture, names: &[&str]) -> String {
        let mut accounts = String::new();
        for name in names {
            let home = fixture.env.home_root.join(format!("claude-{name}"));
            std::fs::create_dir_all(&home).unwrap();
            let env = std::collections::BTreeMap::from([
                (
                    "HOME".to_owned(),
                    fixture.env.home_root.display().to_string(),
                ),
                ("CLAUDE_CONFIG_DIR".to_owned(), home.display().to_string()),
            ]);
            rimz::agents::find_definition("claude")
                .unwrap()
                .managed_integration()
                .unwrap()
                .install(&env, Default::default())
                .unwrap();
            accounts.push_str(&format!(
                "[accounts.claude.{name}]\nhome = '{}'\n",
                home.display()
            ));
        }
        accounts
    }

    fn write_launch_middleware(env: &Env, stem: &str, body: &str) -> PathBuf {
        let dir = env.rimz_home().join("middleware");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{stem}.js"));
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn continue_refill_runs_middleware_for_fresh_seats_and_skips_pure_recorded_continue() {
        let fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        let accounts = install_named_claude_accounts(&fixture, &["work"]);
        write_definition(
            &fixture.env,
            "teams",
            "pair",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Pair.",
        );
        let config = fixture.env.rimz_home().join("config.toml");
        let deny_path = write_launch_middleware(
            &fixture.env,
            "deny",
            "export default function () { return reject('blocked continue refill', ['fix continue']); }\n",
        );
        std::fs::write(
            &config,
            format!("[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n{accounts}"),
        )
        .unwrap();

        let events_before = fixture.env.store().read_events().unwrap().len();
        let rejected = fixture
            .command_args(&["pair", "--continue"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&rejected.stderr);
        assert_eq!(
            rejected.status.code(),
            Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
            "{stderr}"
        );
        assert!(
            stderr.contains(&deny_path.display().to_string())
                && stderr.contains("blocked continue refill")
                && stderr.contains("fix continue"),
            "{stderr}"
        );
        assert_eq!(
            fixture.env.store().read_events().unwrap().len(),
            events_before
        );
        fixture.assert_no_placement();

        write_launch_middleware(
            &fixture.env,
            "rewrite",
            "export default function (req, ctx, next) {\n\
             if (ctx.origin !== 'typed' || ctx.launch.team !== 'pair' || ctx.seat.role !== 'coder' || ctx.seat.source !== null) {\n\
               return reject('unexpected ctx ' + JSON.stringify({ origin: ctx.origin, team: ctx.launch.team, seat: ctx.seat }));\n\
             }\n\
             return next({ ...req, account: 'work', model: 'opus' });\n\
             }\n",
        );
        std::fs::write(
            &config,
            format!("[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['rewrite']\n{accounts}"),
        )
        .unwrap();
        let rewritten = fixture
            .command_args(&["pair", "--continue"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&rewritten.stderr);
        assert!(rewritten.status.success(), "{stderr}");
        assert!(
            stderr.contains("rimz: middleware changed pair.coder:")
                && stderr.contains("account unset -> work")
                && stderr.contains("model unset -> opus"),
            "{stderr}"
        );
        let requests = all_exec_requests(&fixture.trace());
        assert_eq!(requests.len(), 2, "{requests:?}");
        let planner = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("planner"))
            .expect("planner seat");
        let coder = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("coder"))
            .expect("coder seat");
        assert_eq!(planner.identity.params.login, None);
        assert_eq!(
            coder.identity.params.login.as_ref().map(|l| l.as_str()),
            Some("work")
        );
        assert_eq!(coder.identity.params.model.as_deref(), Some("opus"));

        let pure_fixture = Fixture::new(LaunchParams::default(), false, None);
        write_launch_middleware(
            &pure_fixture.env,
            "deny",
            "export default function () { return reject('must not run on recorded continue'); }\n",
        );
        std::fs::write(
            pure_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
        )
        .unwrap();
        let pure = pure_fixture
            .command_args(&["worker", "--continue"])
            .bounded_output()
            .unwrap();
        assert!(
            pure.status.success(),
            "pure recorded continue must skip middleware:\n{}",
            String::from_utf8_lossy(&pure.stderr)
        );
    }

    #[test]
    fn lane_resume_fresh_runs_middleware_and_preserves_fresh_login_order() {
        let fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        let accounts = install_named_claude_accounts(&fixture, &["work", "personal"]);
        write_definition(
            &fixture.env,
            "teams",
            "pair",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Pair.",
        );
        let config = fixture.env.rimz_home().join("config.toml");
        let deny_path = write_launch_middleware(
            &fixture.env,
            "deny",
            "export default function () { return reject('blocked lane fresh'); }\n",
        );
        std::fs::write(
            &config,
            format!("[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n{accounts}"),
        )
        .unwrap();
        let events_before = fixture.env.store().read_events().unwrap().len();
        let rejected = fixture
            .command_args(&["resume", "saved", "--fresh"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&rejected.stderr);
        assert_eq!(
            rejected.status.code(),
            Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
            "{stderr}"
        );
        assert!(
            stderr.contains(&deny_path.display().to_string())
                && stderr.contains("blocked lane fresh"),
            "{stderr}"
        );
        assert_eq!(
            fixture.env.store().read_events().unwrap().len(),
            events_before
        );
        fixture.assert_no_placement();

        write_launch_middleware(
            &fixture.env,
            "split-accounts",
            "export default function (req, ctx, next) {\n\
             if (ctx.origin !== 'typed' || ctx.seat.source !== null) {\n\
               return reject('bad ctx ' + JSON.stringify(ctx));\n\
             }\n\
             if (ctx.seat.role === 'planner') {\n\
               return next({ ...req, account: 'work' });\n\
             }\n\
             if (ctx.seat.role === 'coder') {\n\
               return next({ ...req, account: 'personal', model: 'opus' });\n\
             }\n\
             return reject('unexpected role ' + ctx.seat.role);\n\
             }\n",
        );
        std::fs::write(
            &config,
            format!(
                "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['split-accounts']\n{accounts}"
            ),
        )
        .unwrap();
        let output = fixture
            .command_args(&["resume", "saved", "--fresh"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(
            stderr.contains("rimz: middleware changed seat 0 (pair.planner):")
                && stderr.contains("rimz: middleware changed seat 1 (pair.coder):"),
            "{stderr}"
        );
        let requests = all_exec_requests(&fixture.trace());
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert_eq!(requests[0].identity.params.role.as_deref(), Some("planner"));
        assert_eq!(
            requests[0]
                .identity
                .params
                .login
                .as_ref()
                .map(|l| l.as_str()),
            Some("work")
        );
        assert_eq!(requests[1].identity.params.role.as_deref(), Some("coder"));
        assert_eq!(
            requests[1]
                .identity
                .params
                .login
                .as_ref()
                .map(|l| l.as_str()),
            Some("personal")
        );
        assert_eq!(requests[1].identity.params.model.as_deref(), Some("opus"));
    }

    #[test]
    fn ordinary_lane_resume_refill_runs_middleware_only_for_fresh_seats() {
        let fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        let accounts = install_named_claude_accounts(&fixture, &["work"]);
        write_definition(
            &fixture.env,
            "teams",
            "pair",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Pair.",
        );
        let config = fixture.env.rimz_home().join("config.toml");
        let deny_path = write_launch_middleware(
            &fixture.env,
            "deny",
            "export default function () { return reject('blocked lane refill'); }\n",
        );
        std::fs::write(
            &config,
            format!("[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n{accounts}"),
        )
        .unwrap();
        let events_before = fixture.env.store().read_events().unwrap().len();
        let rejected = fixture
            .command_args(&["resume", "saved"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&rejected.stderr);
        assert_eq!(
            rejected.status.code(),
            Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
            "{stderr}"
        );
        assert!(
            stderr.contains(&deny_path.display().to_string())
                && stderr.contains("blocked lane refill"),
            "{stderr}"
        );
        assert_eq!(
            fixture.env.store().read_events().unwrap().len(),
            events_before
        );
        fixture.assert_no_placement();

        write_launch_middleware(
            &fixture.env,
            "refill-only",
            "export default function (req, ctx, next) {\n\
             if (ctx.seat.role !== 'coder') {\n\
               return reject('resumed seat must not run middleware: ' + ctx.seat.role);\n\
             }\n\
             return next({ ...req, account: 'work', model: 'opus' });\n\
             }\n",
        );
        std::fs::write(
            &config,
            format!(
                "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['refill-only']\n{accounts}"
            ),
        )
        .unwrap();
        let output = fixture
            .command_args(&["resume", "saved"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let requests = all_exec_requests(&fixture.trace());
        assert_eq!(requests.len(), 2, "{requests:?}");
        let planner = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("planner"))
            .expect("planner seat");
        let coder = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("coder"))
            .expect("coder seat");
        assert!(matches!(planner.action, ExecAction::Resume { .. }));
        assert_eq!(planner.identity.params.login, None);
        assert!(matches!(coder.action, ExecAction::Launch { .. }));
        assert_eq!(
            coder.identity.params.login.as_ref().map(|l| l.as_str()),
            Some("work")
        );
        assert_eq!(coder.identity.params.model.as_deref(), Some("opus"));
    }

    #[test]
    fn molt_with_overrides_runs_middleware_with_source_context_while_plain_molt_skips_it() {
        let fixture = Fixture::new(LaunchParams::default(), true, None);
        let accounts = install_named_claude_accounts(&fixture, &["work"]);
        let config = fixture.env.rimz_home().join("config.toml");
        let deny_path = write_launch_middleware(
            &fixture.env,
            "deny",
            "export default function () { return reject('blocked override molt', ['drop overrides']); }\n",
        );
        std::fs::write(
            &config,
            format!("[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n{accounts}"),
        )
        .unwrap();
        let events_before = fixture.env.store().read_events().unwrap().len();
        let refused = fixture
            .command_args(&["molt", "--model", "claude-sonnet-4-6", "continue the work"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        let refused_stderr = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(
            refused.status.code(),
            Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
            "{refused_stderr}"
        );
        assert!(
            refused_stderr.contains(&deny_path.display().to_string())
                && refused_stderr.contains("blocked override molt")
                && refused_stderr.contains("drop overrides"),
            "{refused_stderr}"
        );
        assert_eq!(
            fixture.env.store().read_events().unwrap().len(),
            events_before
        );

        write_launch_middleware(
            &fixture.env,
            "molt-rewrite",
            "export default function (req, ctx, next) {\n\
             const src = ctx.seat.source;\n\
             if (ctx.origin !== 'agent' || !ctx.caller || !src || src.address !== '@bright-otter#saved' || src.kind !== 'claude' || src.account !== 'default' || src.profile !== 'worker' || ctx.seat.prompt !== 'continue the work') {\n\
               return reject('unexpected molt ctx ' + JSON.stringify({ origin: ctx.origin, caller: ctx.caller, seat: ctx.seat }));\n\
             }\n\
             return next({ ...req, account: 'work', model: 'claude-opus-4-6' });\n\
             }\n",
        );
        std::fs::write(
            &config,
            format!(
                "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['molt-rewrite']\n{accounts}"
            ),
        )
        .unwrap();
        let rewritten = fixture
            .command_args(&["molt", "--model", "claude-sonnet-4-6", "continue the work"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        let rewritten_stderr = String::from_utf8_lossy(&rewritten.stderr);
        assert!(rewritten.status.success(), "{rewritten_stderr}");
        assert!(
            rewritten_stderr.contains("rimz: middleware changed worker:")
                && rewritten_stderr.contains("account unset -> work")
                && rewritten_stderr.contains("model claude-sonnet-4-6 -> claude-opus-4-6"),
            "{rewritten_stderr}"
        );
        let rows = fixture.env.store().audit_rows().unwrap();
        let replacement = rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("saved-launch") && row.epoch == 1)
            .expect("molt replacement row");
        assert_eq!(replacement.login.as_ref().map(|l| l.as_str()), Some("work"));
        assert_eq!(replacement.model.as_deref(), Some("claude-opus-4-6"));

        let plain_fixture = Fixture::new(LaunchParams::default(), true, None);
        write_launch_middleware(
            &plain_fixture.env,
            "deny",
            "export default function () { return reject('must not run on plain molt'); }\n",
        );
        std::fs::write(
            plain_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
        )
        .unwrap();
        let plain = plain_fixture
            .command_args(&["molt", "continue the work"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        assert!(
            plain.status.success(),
            "plain molt must skip middleware:\n{}",
            String::from_utf8_lossy(&plain.stderr)
        );
    }

    #[test]
    fn fork_runs_middleware_with_source_context_and_refuses_fixed_provider_or_account_rewrites() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        let accounts = install_named_claude_accounts(&fixture, &["work"]);
        write_definition(
            &fixture.env,
            "agents",
            "codex_worker",
            "description: Codex worker\nharness: codex\nmode: ask\ntools: []",
            "Work.",
        );
        let config = fixture.env.rimz_home().join("config.toml");

        let deny_path = write_launch_middleware(
            &fixture.env,
            "deny",
            "export default function () { return reject('blocked fork', ['use resume']); }\n",
        );
        std::fs::write(
            &config,
            format!("[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n{accounts}"),
        )
        .unwrap();
        let events_before = fixture.env.store().read_events().unwrap().len();
        let rejected = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&rejected.stderr);
        assert_eq!(
            rejected.status.code(),
            Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
            "{stderr}"
        );
        assert!(
            stderr.contains(&deny_path.display().to_string())
                && stderr.contains("blocked fork")
                && stderr.contains("use resume"),
            "{stderr}"
        );
        assert_eq!(
            fixture.env.store().read_events().unwrap().len(),
            events_before
        );
        fixture.assert_no_placement();

        for (stem, script, expected_field, expected_reason) in [
            (
                "bad-account",
                "export default function (req, ctx, next) { return next({ ...req, account: 'work' }); }\n",
                "account",
                "`account` is fixed on a fork",
            ),
            (
                "clear-account",
                "export default function (req, ctx, next) { const nextReq = { ...req }; delete nextReq.account; return next(nextReq); }\n",
                "account",
                "`account` is fixed on a fork",
            ),
            (
                "bad-harness",
                "export default function (req, ctx, next) { return next({ ...req, harness: 'codex' }); }\n",
                "harness",
                "`provider` is fixed on a fork",
            ),
            (
                "bad-model",
                "export default function (req, ctx, next) { return next({ ...req, model: 'gpt-5.4' }); }\n",
                "model",
                "`provider` is fixed on a fork",
            ),
            (
                "bad-profile",
                "export default function (req, ctx, next) { return next({ ...req, profile: 'codex_worker' }); }\n",
                "profile",
                "`provider` is fixed on a fork",
            ),
        ] {
            let path = write_launch_middleware(&fixture.env, stem, script);
            std::fs::write(
                &config,
                format!(
                    "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['{stem}']\n{accounts}"
                ),
            )
            .unwrap();
            let output = fixture
                .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
                .bounded_output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                output.status.code(),
                Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
                "{stem}: {stderr}"
            );
            assert!(
                stderr.contains("after middleware")
                    && stderr.contains(&path.display().to_string())
                    && stderr.contains(expected_field)
                    && stderr.contains(expected_reason),
                "{stem}: {stderr}"
            );
            assert_eq!(
                fixture.env.store().read_events().unwrap().len(),
                events_before,
                "{stem}"
            );
            fixture.assert_no_placement();
        }

        write_launch_middleware(
            &fixture.env,
            "hold-timeout",
            "export default function () { return hold('waiting on fork', { key: 'fork-hold' }); }\n",
        );
        std::fs::write(
            &config,
            format!(
                "[agents]\nisolation = 'host'\n[throttle]\nwait-timeout = '1s'\n[middleware]\nlaunch = ['hold-timeout']\n{accounts}"
            ),
        )
        .unwrap();
        let held = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
            .bounded_output()
            .unwrap();
        let held_stderr = String::from_utf8_lossy(&held.stderr);
        assert_eq!(
            held.status.code(),
            Some(i32::from(rimz::config::LAUNCH_REFUSAL_EXIT_CODE)),
            "{held_stderr}"
        );
        assert!(
            held_stderr.contains("rimz: waiting to start:")
                && held_stderr.contains("waiting on fork")
                && held_stderr.contains("start held for"),
            "{held_stderr}"
        );
        assert_eq!(
            fixture.env.store().read_events().unwrap().len(),
            events_before
        );

        write_launch_middleware(
            &fixture.env,
            "fork-ok",
            "export default function (req, ctx, next) {\n\
             const src = ctx.seat.source;\n\
             if (req.harness !== 'claude' || req.account !== 'default' || req.model !== 'sonnet' || req.mode !== 'auto' || ctx.origin !== 'typed' || !src || src.address !== '@bright-otter#saved' || src.kind !== 'claude' || src.account !== 'default' || src.profile !== 'worker') {\n\
               return reject('unexpected fork inputs ' + JSON.stringify({ req, ctx }));\n\
             }\n\
             const plan = next({ ...req, mode: 'ask' });\n\
             if (plan.kind !== 'claude' || plan.account !== 'default' || plan.mode !== 'ask') {\n\
               return reject('unexpected fork plan ' + JSON.stringify(plan));\n\
             }\n\
             return note(plan, 'fork policy ok');\n\
             }\n",
        );
        std::fs::write(
            &config,
            format!("[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['fork-ok']\n{accounts}"),
        )
        .unwrap();
        let ok = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
            .bounded_output()
            .unwrap();
        let ok_stderr = String::from_utf8_lossy(&ok.stderr);
        assert!(ok.status.success(), "{ok_stderr}");
        assert!(
            ok_stderr.contains("rimz: middleware changed worker: mode auto -> ask"),
            "{ok_stderr}"
        );
        let request = fixture.request();
        assert!(matches!(request.action, ExecAction::Fork { .. }));
        assert_eq!(request.identity.params.mode, Some(PermissionMode::Ask));
    }

    #[test]
    fn single_session_resume_does_not_run_middleware() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        write_launch_middleware(
            &fixture.env,
            "deny",
            "export default function () { return reject('must not run on single-session resume'); }\n",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['deny']\n",
        )
        .unwrap();
        let output = fixture.output("@bright-otter");
        assert!(
            output.status.success(),
            "single-session resume must skip middleware:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(fixture.trace().contains("action\tnew-tab"));
    }

    #[test]
    fn fork_effort_edit_preserves_recorded_model_and_mode() {
        let fixture = Fixture::new(
            LaunchParams {
                mode: Some(PermissionMode::Auto),
                record: Some(rimz::agents::LaunchRecord::replay_or_new(
                    None,
                    Some("opus"),
                    None,
                    None,
                )),
                ..Default::default()
            },
            false,
            None,
        );
        write_launch_middleware(
            &fixture.env,
            "set-effort",
            "export default function (req, _ctx, next) {\n\
             if (req.model !== 'opus' || req.mode !== 'auto') {\n\
               return reject('missing recorded posture ' + JSON.stringify(req));\n\
             }\n\
             return next({ ...req, effort: 'low' });\n\
             }\n",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['set-effort']\n",
        )
        .unwrap();
        let output = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let request = fixture.request();
        assert_eq!(request.identity.params.model.as_deref(), Some("opus"));
        assert_eq!(request.identity.params.mode, Some(PermissionMode::Auto));
        assert_eq!(request.identity.params.effort.as_deref(), Some("low"));
        let record = request.identity.params.record.as_deref().unwrap();
        assert_eq!(record.model.as_deref(), Some("opus"));
        assert_eq!(record.effort.as_deref(), Some("low"));

        write_launch_middleware(
            &fixture.env,
            "set-max-turns",
            "export default function (req, _ctx, next) { return next({ ...req, maxTurns: 3 }); }\n",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['set-max-turns']\n",
        )
        .unwrap();
        let turns_out = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin-turns"])
            .bounded_output()
            .unwrap();
        let turns_stderr = String::from_utf8_lossy(&turns_out.stderr);
        assert!(turns_out.status.success(), "{turns_stderr}");
        let turns_req = fixture.request();
        assert_eq!(turns_req.identity.params.model.as_deref(), Some("opus"));
        assert_eq!(turns_req.identity.params.mode, Some(PermissionMode::Auto));
        let ExecAction::Fork { extra_args, .. } = &turns_req.action else {
            panic!("expected fork action: {:?}", turns_req.action);
        };
        assert!(
            extra_args
                .windows(2)
                .any(|window| window == ["--max-turns", "3"]),
            "{extra_args:?}"
        );
    }

    #[test]
    fn fork_pi_source_preserves_harness_on_effort_edit_and_overrides_model_on_model_rewrite() {
        let env = Env::new();
        let cwd = env.project_root.join("checkout");
        let fixture = Fixture::at_cwd(
            env,
            cwd,
            LaunchParams {
                mode: Some(PermissionMode::Yolo),
                record: Some(Box::new(rimz::agents::LaunchRecord {
                    model: Some("anthropic/claude-sonnet-4-6".into()),
                    harness: Some("pi".into()),
                    ..Default::default()
                })),
                ..Default::default()
            },
            false,
            None,
            "pi",
        );
        write_definition(
            &fixture.env,
            "agents",
            "worker",
            "description: Worker\nharness: claude\nmodel: sonnet\nmode: ask\ntools: []",
            "Work.",
        );
        let config = fixture.env.rimz_home().join("config.toml");

        write_launch_middleware(
            &fixture.env,
            "pi-effort",
            "export default function (req, _ctx, next) {\n\
             if (req.harness !== 'pi' || req.model !== 'anthropic/claude-sonnet-4-6') {\n\
               return reject('bad pi base ' + JSON.stringify(req));\n\
             }\n\
             return next({ ...req, effort: 'low' });\n\
             }\n",
        );
        std::fs::write(
            &config,
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['pi-effort']\n",
        )
        .unwrap();
        let effort_out = fixture
            .command_args(&[
                "fork",
                "@bright-otter",
                "--new-tab",
                "--name",
                "twin-effort",
            ])
            .bounded_output()
            .unwrap();
        let effort_stderr = String::from_utf8_lossy(&effort_out.stderr);
        assert!(effort_out.status.success(), "{effort_stderr}");
        let effort_req = fixture.request();
        assert_eq!(
            effort_req.identity.params.model.as_deref(),
            Some("anthropic/claude-sonnet-4-6")
        );
        assert_eq!(effort_req.identity.params.effort.as_deref(), Some("low"));
        assert!(!effort_req.identity.resume_model_override);

        write_launch_middleware(
            &fixture.env,
            "pi-model",
            "export default function (req, _ctx, next) {\n\
             return next({ ...req, model: 'anthropic/claude-opus-4-6' });\n\
             }\n",
        );
        std::fs::write(
            &config,
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['pi-model']\n",
        )
        .unwrap();
        let model_out = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin-model"])
            .bounded_output()
            .unwrap();
        let model_stderr = String::from_utf8_lossy(&model_out.stderr);
        assert!(model_out.status.success(), "{model_stderr}");
        let model_req = fixture.request();
        assert_eq!(
            model_req.identity.params.model.as_deref(),
            Some("anthropic/claude-opus-4-6")
        );
        assert!(model_req.identity.resume_model_override);
    }

    #[test]
    fn fork_keeps_pinned_account_tier_entry_without_availability_fallback() {
        for failed_tab in [false, true] {
            let fixture = Fixture::new(LaunchParams::default(), false, None);
            write_definition(
                &fixture.env,
                "agents",
                "worker",
                "description: Worker\nharness: claude\nmode: ask\ntools: []",
                "Work.",
            );
            write_launch_middleware(
                &fixture.env,
                "to-senior",
                "export default function (req, _ctx, next) {\n\
                 const plan = next({ ...req, model: 'senior' });\n\
                 if (plan.kind !== 'claude' || plan.model !== 'opus' || plan.ready !== 'no' || plan.reason !== 'exhausted' || plan.passes.length !== 0) {\n\
                   return reject('unexpected pinned fork plan ' + JSON.stringify(plan));\n\
                 }\n\
                 return plan;\n\
                 }\n",
            );
            std::fs::write(
                fixture.env.rimz_home().join("config.toml"),
                "[agents]\nisolation = 'host'\n[tiers]\njunior = ['sol']\nsenior = ['opus', 'sonnet']\n[middleware]\nlaunch = ['to-senior']\n",
            )
            .unwrap();
            fixture
                .env
                .publish_rate_limits(&rimz::agents::RateLimitsCache {
                    entries: [(
                        rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
                        rimz::agents::RateLimitCacheEntry {
                            limits: rimz::agents::AgentRateLimits {
                                windows: vec![rimz::agents::RateLimitWindow {
                                    scope: Some(rimz::agents::RateLimitWindowScope {
                                        id: "model:opus".into(),
                                        label: "opus".into(),
                                    }),
                                    used_percentage: Some(100),
                                    resets_at: Some(
                                        jiff::Timestamp::now()
                                            + jiff::SignedDuration::from_secs(3600),
                                    ),
                                    duration_mins: Some(10080),
                                    ..Default::default()
                                }],
                            },
                            ..Default::default()
                        },
                    )]
                    .into_iter()
                    .collect(),
                    ..Default::default()
                });
            let mut command =
                fixture.command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"]);
            command.env(
                "RIMZ_TEST_ZELLIJ_ASSIST_LOG",
                fixture.env.rimz_home().join("logs/assists.log.jsonl"),
            );
            if failed_tab {
                command.env("RIMZ_TEST_ZELLIJ_FAIL_NEW_TAB", "1");
            }
            let output = command.bounded_output().unwrap();
            assert_eq!(
                output.status.success(),
                !failed_tab,
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let request = fixture.request();
            let tier = request.identity.params.tier.as_ref().unwrap();
            assert_eq!(tier.model, "opus");
            assert!(tier.skipped.is_empty(), "{tier:?}");
            let mw = request
                .identity
                .params
                .middleware
                .as_ref()
                .expect("fork rewrite must stamp middleware");
            assert_eq!(
                mw.changes,
                vec![rimz::agents::MiddlewareFieldChange {
                    field: "model".to_owned(),
                    before: Some(rimz::agents::MiddlewareValue::String("sonnet".to_owned())),
                    after: Some(rimz::agents::MiddlewareValue::String("senior".to_owned())),
                }]
            );
            let assists =
                rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None);
            if failed_tab {
                assert!(
                    assists.is_empty(),
                    "failed placement writes no assists: {assists:#?}"
                );
            } else {
                assert_eq!(
                    assists.len(),
                    1,
                    "expected only middleware_change (no tier_fallback): {assists:#?}"
                );
                assert!(matches!(
                    &assists[0].assist,
                    rimz::harness::assist_log::Assist::MiddlewareChange { changes, .. }
                        if changes == &mw.changes
                ));
            }
            assert!(fixture.trace().contains("assists-before-new-tab\t0"));
        }
    }

    #[test]
    fn fork_tier_rewrite_on_exhausted_account_does_not_walk_to_another_provider() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        write_definition(
            &fixture.env,
            "agents",
            "worker",
            "description: Worker\nharness: claude\nmode: ask\ntools: []",
            "Work.",
        );
        write_definition(
            &fixture.env,
            "agents",
            "senior-worker",
            "description: Senior worker\ntier: senior\nmode: ask\ntools: []",
            "Work.",
        );
        write_launch_middleware(
            &fixture.env,
            "to-senior-profile",
            "export default function (req, _ctx, next) {\n\
             const plan = next({ ...req, profile: 'senior-worker' });\n\
             if (plan.kind !== 'claude' || plan.model !== 'opus' || plan.ready !== 'no' || plan.reason !== 'exhausted' || plan.passes.length !== 0) {\n\
               return reject('unexpected cross-provider fork plan ' + JSON.stringify(plan));\n\
             }\n\
             return plan;\n\
             }\n",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[tiers]\njunior = ['sonnet']\nsenior = ['opus', 'sol']\n[middleware]\nlaunch = ['to-senior-profile']\n",
        )
        .unwrap();
        fixture
            .env
            .publish_rate_limits(&rimz::agents::RateLimitsCache {
                entries: [(
                    rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
                    rimz::agents::RateLimitCacheEntry {
                        limits: rimz::agents::AgentRateLimits {
                            windows: vec![rimz::agents::RateLimitWindow {
                                scope: Some(rimz::agents::RateLimitWindowScope {
                                    id: "model:opus".into(),
                                    label: "opus".into(),
                                }),
                                used_percentage: Some(100),
                                resets_at: Some(
                                    jiff::Timestamp::now() + jiff::SignedDuration::from_secs(3600),
                                ),
                                duration_mins: Some(10080),
                                ..Default::default()
                            }],
                        },
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            });
        let output = fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let request = fixture.request();
        let tier = request.identity.params.tier.as_ref().unwrap();
        assert_eq!(tier.model, "opus");
        assert!(tier.skipped.is_empty(), "{tier:?}");
        let assists =
            rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None);
        assert_eq!(assists.len(), 1, "{assists:#?}");
        assert!(matches!(
            &assists[0].assist,
            rimz::harness::assist_log::Assist::MiddlewareChange { .. }
        ));
    }

    #[test]
    fn middleware_stamp_and_assist_lifecycle_across_launch_resume_fork_and_stats() {
        use rimz::agents::{MiddlewareFieldChange, MiddlewareStamp, MiddlewareValue};

        let fixture = Fixture::new(LaunchParams::default(), false, None);
        write_definition(
            &fixture.env,
            "agents",
            "worker",
            "description: Worker\nharness: claude\nmode: ask\ntools: []",
            "Work.",
        );
        let config = fixture.env.rimz_home().join("config.toml");

        write_launch_middleware(
            &fixture.env,
            "pass",
            "export default (req, _ctx, next) => next(req);\n",
        );
        std::fs::write(
            &config,
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['pass']\n",
        )
        .unwrap();
        let out = fixture.command_args(&["worker"]).bounded_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(fixture.request().identity.params.middleware.is_none());
        assert!(
            rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None)
                .is_empty()
        );

        write_launch_middleware(
            &fixture.env,
            "note-only",
            "export default (req, _ctx, next) => note(next(req), 'checked room');\n",
        );
        std::fs::write(
            &config,
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['note-only']\n",
        )
        .unwrap();
        let out = fixture.command_args(&["worker"]).bounded_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let note_mw = fixture
            .request()
            .identity
            .params
            .middleware
            .expect("note-only launch must be stamped");
        assert!(note_mw.changes.is_empty());
        assert_eq!(note_mw.notes, vec!["checked room"]);
        assert!(
            rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None)
                .is_empty()
        );

        write_launch_middleware(
            &fixture.env,
            "rewrite",
            "export default (req, _ctx, next) => note(next({ ...req, model: 'sonnet', fast: true }), 'routed');\n",
        );
        std::fs::write(
            &config,
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['rewrite']\n",
        )
        .unwrap();
        let fail_out = fixture
            .command_args(&["worker"])
            .env("RIMZ_TEST_ZELLIJ_FAIL_NEW_TAB", "1")
            .bounded_output()
            .unwrap();
        assert!(!fail_out.status.success());
        assert!(
            rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None)
                .is_empty()
        );

        let ok_out = fixture.command_args(&["worker"]).bounded_output().unwrap();
        assert!(
            ok_out.status.success(),
            "{}",
            String::from_utf8_lossy(&ok_out.stderr)
        );
        let launch_mw = fixture
            .request()
            .identity
            .params
            .middleware
            .expect("edited launch must be stamped");
        assert_eq!(
            launch_mw.changes,
            vec![
                MiddlewareFieldChange {
                    field: "model".to_owned(),
                    before: None,
                    after: Some(MiddlewareValue::String("sonnet".to_owned())),
                },
                MiddlewareFieldChange {
                    field: "fast".to_owned(),
                    before: None,
                    after: Some(MiddlewareValue::Bool(true)),
                },
            ]
        );
        assert_eq!(launch_mw.notes, vec!["routed"]);
        let assists =
            rimz::harness::assist_log::recent(&fixture.env.rimz_home().join("logs"), None);
        assert_eq!(assists.len(), 1);

        let stats_json_out = fixture
            .subcommand_args("stats", &["--assists", "--json"])
            .bounded_output()
            .unwrap();
        assert!(
            stats_json_out.status.success(),
            "{}",
            String::from_utf8_lossy(&stats_json_out.stderr)
        );
        let stats_json: serde_json::Value = serde_json::from_slice(&stats_json_out.stdout).unwrap();
        assert_eq!(stats_json["rollup"]["middleware_changes"], 1);
        assert_eq!(stats_json["events"][0]["assist"], "middleware_change");
        assert_eq!(
            stats_json["events"][0]["notes"],
            serde_json::json!(["routed"])
        );

        let stats_text_out = fixture
            .subcommand_args("stats", &["--assists"])
            .bounded_output()
            .unwrap();
        assert!(stats_text_out.status.success());
        let stats_text = String::from_utf8_lossy(&stats_text_out.stdout);
        assert!(stats_text.contains("Middleware change: 1"), "{stats_text}");
        assert!(
            stats_text
                .contains("worker: middleware changed model unset → sonnet, fast unset → true"),
            "{stats_text}"
        );

        let prior_stamp = MiddlewareStamp::new(
            vec![MiddlewareFieldChange {
                field: "model".to_owned(),
                before: None,
                after: Some(MiddlewareValue::String("opus".to_owned())),
            }],
            vec!["prior".to_owned()],
        );
        let replay_fixture = Fixture::new(
            LaunchParams {
                profile: Some("worker".to_owned()),
                middleware: Some(Box::new(prior_stamp.clone())),
                record: Some(Box::new(rimz::agents::LaunchRecord {
                    model: Some("opus".to_owned()),
                    ..Default::default()
                })),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &replay_fixture.env,
            "agents",
            "worker",
            "description: Worker\nharness: claude\nmode: ask\ntools: []",
            "Work.",
        );
        let replay_config = replay_fixture.env.rimz_home().join("config.toml");
        std::fs::write(&replay_config, "[agents]\nisolation = 'host'\n").unwrap();

        let plain_resume = replay_fixture.output("@bright-otter");
        assert!(
            plain_resume.status.success(),
            "{}",
            String::from_utf8_lossy(&plain_resume.stderr)
        );
        assert_eq!(
            replay_fixture
                .request()
                .identity
                .params
                .middleware
                .as_deref(),
            Some(&prior_stamp)
        );
        assert!(
            rimz::harness::assist_log::recent(&replay_fixture.env.rimz_home().join("logs"), None)
                .is_empty()
        );

        let override_resume = replay_fixture
            .command_args(&["resume", "@bright-otter", "--model", "sonnet"])
            .bounded_output()
            .unwrap();
        assert!(
            override_resume.status.success(),
            "{}",
            String::from_utf8_lossy(&override_resume.stderr)
        );
        assert_eq!(
            replay_fixture
                .request()
                .identity
                .params
                .middleware
                .as_deref(),
            Some(&prior_stamp)
        );
        assert!(
            rimz::harness::assist_log::recent(&replay_fixture.env.rimz_home().join("logs"), None)
                .is_empty()
        );

        let iso_resume = replay_fixture
            .command_args(&["resume", "@bright-otter", "--isolation", "host"])
            .bounded_output()
            .unwrap();
        assert!(
            iso_resume.status.success(),
            "{}",
            String::from_utf8_lossy(&iso_resume.stderr)
        );
        assert_eq!(
            replay_fixture
                .request()
                .identity
                .params
                .middleware
                .as_deref(),
            Some(&prior_stamp)
        );

        write_launch_middleware(
            &replay_fixture.env,
            "fork-fast",
            "export default (req, _ctx, next) => next({ ...req, fast: true });\n",
        );
        std::fs::write(
            &replay_config,
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['fork-fast']\n",
        )
        .unwrap();
        let fork_out = replay_fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin-fast"])
            .bounded_output()
            .unwrap();
        assert!(
            fork_out.status.success(),
            "{}",
            String::from_utf8_lossy(&fork_out.stderr)
        );
        let fork_mw = replay_fixture
            .request()
            .identity
            .params
            .middleware
            .expect("non-routing fork edit must be stamped");
        assert_eq!(
            fork_mw.changes,
            vec![MiddlewareFieldChange {
                field: "fast".to_owned(),
                before: None,
                after: Some(MiddlewareValue::Bool(true)),
            }]
        );
        assert!(fork_mw.notes.is_empty());
        let fork_assists =
            rimz::harness::assist_log::recent(&replay_fixture.env.rimz_home().join("logs"), None);
        assert_eq!(fork_assists.len(), 1);
    }

    #[test]
    fn override_molt_without_middleware_changes_clears_prior_stamp_after_attach() {
        use rimz::agents::{MiddlewareFieldChange, MiddlewareStamp, MiddlewareValue};

        let prior_stamp = MiddlewareStamp::new(
            vec![MiddlewareFieldChange {
                field: "model".to_owned(),
                before: None,
                after: Some(MiddlewareValue::String("claude-opus-4-6".to_owned())),
            }],
            vec!["prior".to_owned()],
        );
        let prior_labels: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let initial_params = || LaunchParams {
            profile: Some("worker".to_owned()),
            middleware: Some(Box::new(prior_stamp.clone())),
            labels: prior_labels.clone(),
            record: Some(Box::new(rimz::agents::LaunchRecord {
                model: Some("claude-opus-4-6".to_owned()),
                ..Default::default()
            })),
            ..Default::default()
        };

        let split_request = |fixture: &Fixture| -> ExecRequest {
            let trace = fixture.trace();
            let argv: Vec<String> = trace
                .lines()
                .rev()
                .find(|line| line.contains("action\tnew-pane"))
                .expect("molt new-pane trace line")
                .split('\t')
                .map(str::to_owned)
                .collect();
            super::decode_exec_request(&argv)
        };

        let plain_fixture = Fixture::new(initial_params(), true, None);
        std::fs::write(
            plain_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        let plain_out = plain_fixture
            .command_args(&["molt", "keep posture"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        assert!(
            plain_out.status.success(),
            "{}",
            String::from_utf8_lossy(&plain_out.stderr)
        );
        let plain_req = split_request(&plain_fixture);
        assert_eq!(
            plain_req.identity.params.middleware.as_deref(),
            Some(&prior_stamp)
        );
        assert_eq!(plain_req.identity.params.labels, prior_labels);
        let plain_rows = plain_fixture.env.store().audit_rows().unwrap();
        let plain_replacement = plain_rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("saved-launch") && row.epoch == 1)
            .expect("plain molt replacement row");
        assert_eq!(plain_replacement.middleware.as_deref(), Some(&prior_stamp));
        assert_eq!(plain_replacement.labels, prior_labels);
        assert!(
            !rimz::harness::assist_log::recent(&plain_fixture.env.rimz_home().join("logs"), None)
                .iter()
                .any(|entry| matches!(
                    entry.assist,
                    rimz::harness::assist_log::Assist::MiddlewareChange { .. }
                ))
        );

        let override_fixture = Fixture::new(initial_params(), true, None);
        write_launch_middleware(
            &override_fixture.env,
            "pass",
            "export default (req, _ctx, next) => next(req);\n",
        );
        std::fs::write(
            override_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['pass']\n",
        )
        .unwrap();
        let override_out = override_fixture
            .command_args(&["molt", "--model", "claude-sonnet-4-6", "continue"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        assert!(
            override_out.status.success(),
            "{}",
            String::from_utf8_lossy(&override_out.stderr)
        );
        let replacement_req = split_request(&override_fixture);
        assert!(replacement_req.identity.params.record.is_some());
        assert!(replacement_req.identity.params.middleware.is_none());
        assert!(replacement_req.identity.params.labels.is_empty());
        let workspace = override_fixture
            .env
            .resolve_workspace(&override_fixture.env.project_root);
        let store = override_fixture.env.store();
        let rows = store.audit_rows().unwrap();
        let bound = rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("saved-launch") && row.epoch == 1)
            .expect("override molt replacement row");
        assert!(bound.middleware.is_none());
        assert!(bound.labels.is_empty());

        let attached_pane = rimz::ids::PaneId::from_parts(rimz::MuxName::Zellij, "terminal_9999");
        let real_session = rimz::ids::AgentSessionId::from("molt-replacement-session");
        let attached_owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            real_session.as_str(),
        );
        let mut start_obs = rimz::agents::AgentLifecycleObservation::new(
            Some(real_session.clone()),
            rimz::agents::LifecycleSignal::Registered,
        );
        start_obs.launch_id = bound.launch_id.clone();
        start_obs.launch.epoch = Some(bound.epoch);
        start_obs.pane_id = Some(attached_pane.clone());
        start_obs.runtime_owner = Some(attached_owner.clone());
        store
            .append_event(&rimz::store::event::EventEnvelope::agent_lifecycle(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                bound.kind.as_str(),
                "SessionStart",
                &start_obs,
            ))
            .unwrap();
        store
            .attach_agent_pane(
                &bound.kind,
                &real_session,
                bound.launch_id.as_ref(),
                &bound.login.clone().unwrap_or_default(),
                &workspace.session_name,
                &attached_pane,
                attached_owner,
                replacement_req.identity.params.isolation,
                None,
                Some(&replacement_req.identity.params),
            )
            .unwrap();
        let after_attach = store.audit_rows().unwrap();
        let attached_row = after_attach
            .iter()
            .find(|row| row.agent_id == real_session)
            .expect("attached replacement row");
        assert!(attached_row.middleware.is_none());
        assert!(attached_row.labels.is_empty());
        assert!(
            !rimz::harness::assist_log::recent(
                &override_fixture.env.rimz_home().join("logs"),
                None
            )
            .iter()
            .any(|entry| matches!(
                entry.assist,
                rimz::harness::assist_log::Assist::MiddlewareChange { .. }
            ))
        );
    }

    #[test]
    fn middleware_labels_lifecycle_across_launch_visibility_resume_refill_molt_and_fork() {
        let initial_labels: std::collections::BTreeSet<String> = ["acct:work", "heavy"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        let launch_fixture = Fixture::new(LaunchParams::default(), false, None);
        write_launch_middleware(
            &launch_fixture.env,
            "tag-only",
            "export default (req, _ctx, next) => label(label(next(req), 'heavy'), 'acct:work');\n",
        );
        std::fs::write(
            launch_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag-only']\n",
        )
        .unwrap();
        let launch_out = launch_fixture
            .command_args(&["worker"])
            .bounded_output()
            .unwrap();
        assert!(
            launch_out.status.success(),
            "{}",
            String::from_utf8_lossy(&launch_out.stderr)
        );
        let launch_params = launch_fixture.request().identity.params;
        assert_eq!(launch_params.labels, initial_labels);
        assert!(launch_params.middleware.is_none());
        assert!(
            rimz::harness::assist_log::recent(&launch_fixture.env.rimz_home().join("logs"), None)
                .is_empty()
        );
        assert!(
            !launch_fixture
                .env
                .rimz_home()
                .join("logs/middleware.log.jsonl")
                .exists()
        );

        let publish_live_pane = |fixture: &Fixture| {
            let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
            let runtime = fixture.env.runtime_paths();
            runtime.ensure_dirs().unwrap();
            let frame = rimz::sidebar::frame::assemble_frame(
                vec![rimz::pane::PaneRef {
                    pane_id: PaneId::from_parts(MuxName::Zellij, "terminal_2"),
                    session_name: workspace.session_name.clone(),
                    view_id: Some("1".to_owned()),
                    view_kind: Some(rimz::ids::ViewKind::Tab),
                    view_name: Some("room".to_owned()),
                    title: None,
                    is_floating: false,
                    command: Some("claude".to_owned()),
                    foreground_cmdline: None,
                    spawn_command: None,
                    cwd: Some(fixture.cwd.display().to_string()),
                    pane_pid: None,
                    pane_process_start: None,
                    hosted_agent_kind: None,
                    hosted_agent_process_start: None,
                    resumed_session_id: None,
                    elevated_agent: None,
                    first_seen_at_ms: None,
                }],
                rimz::utils::time::unix_now_ms(),
                &workspace.session_name,
            );
            rimz::disk::atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), &frame)
                .unwrap();
        };

        let plain_live = Fixture::new(LaunchParams::default(), true, None);
        publish_live_pane(&plain_live);
        std::fs::write(
            plain_live.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        let plain_list_out = plain_live
            .command_args(&["list", "--all", "--json"])
            .bounded_output()
            .unwrap();
        assert!(plain_list_out.status.success());
        let plain_list: serde_json::Value = serde_json::from_slice(&plain_list_out.stdout).unwrap();
        assert_eq!(plain_list["agents"].as_array().unwrap().len(), 1);
        assert!(plain_list["agents"][0].get("labels").is_none());
        let plain_show_out = plain_live
            .command_args(&["show", "@bright-otter"])
            .bounded_output()
            .unwrap();
        assert!(plain_show_out.status.success());
        assert!(!String::from_utf8_lossy(&plain_show_out.stdout).contains("labels"));
        let plain_explain_out = plain_live
            .command_args(&["explain", "@bright-otter", "--json"])
            .bounded_output()
            .unwrap();
        assert!(plain_explain_out.status.success());
        let plain_explain: serde_json::Value =
            serde_json::from_slice(&plain_explain_out.stdout).unwrap();
        assert!(plain_explain.get("labels").is_none());

        let labeled_live = Fixture::new(
            LaunchParams {
                labels: initial_labels.clone(),
                ..Default::default()
            },
            true,
            None,
        );
        publish_live_pane(&labeled_live);
        std::fs::write(
            labeled_live.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n",
        )
        .unwrap();
        let list_out = labeled_live
            .command_args(&["list", "--all", "--json"])
            .bounded_output()
            .unwrap();
        assert!(
            list_out.status.success(),
            "{}",
            String::from_utf8_lossy(&list_out.stderr)
        );
        let list_json: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
        assert_eq!(list_json["agents"].as_array().unwrap().len(), 1);
        assert_eq!(
            list_json["agents"][0]["labels"],
            serde_json::json!(["acct:work", "heavy"])
        );
        assert!(list_json["agents"][0].get("middleware").is_none());

        let show_text_out = labeled_live
            .command_args(&["show", "@bright-otter"])
            .bounded_output()
            .unwrap();
        assert!(
            show_text_out.status.success(),
            "{}",
            String::from_utf8_lossy(&show_text_out.stderr)
        );
        let show_text = String::from_utf8_lossy(&show_text_out.stdout);
        assert!(
            show_text.contains("labels") && show_text.contains(r#""acct:work", "heavy""#),
            "{show_text}"
        );

        let show_json_out = labeled_live
            .command_args(&["show", "@bright-otter", "--json"])
            .bounded_output()
            .unwrap();
        assert!(show_json_out.status.success());
        let show_json: serde_json::Value = serde_json::from_slice(&show_json_out.stdout).unwrap();
        assert_eq!(
            show_json["agent"]["labels"],
            serde_json::json!(["acct:work", "heavy"])
        );

        let explain_text_out = labeled_live
            .command_args(&["explain", "@bright-otter"])
            .bounded_output()
            .unwrap();
        assert!(
            explain_text_out.status.success(),
            "{}",
            String::from_utf8_lossy(&explain_text_out.stderr)
        );
        let explain_text = String::from_utf8_lossy(&explain_text_out.stdout);
        assert!(
            explain_text.contains("labels") && explain_text.contains(r#""acct:work", "heavy""#),
            "{explain_text}"
        );
        let explain_json_out = labeled_live
            .command_args(&["explain", "@bright-otter", "--json"])
            .bounded_output()
            .unwrap();
        assert!(explain_json_out.status.success());
        let explain_json: serde_json::Value =
            serde_json::from_slice(&explain_json_out.stdout).unwrap();
        assert_eq!(
            explain_json["labels"],
            serde_json::json!(["acct:work", "heavy"])
        );

        write_launch_middleware(
            &labeled_live.env,
            "molt-retag",
            "export default function (req, ctx, next) {\n\
             const src = ctx.seat.source;\n\
             if (!src || JSON.stringify(src.labels) !== JSON.stringify(['acct:work', 'heavy'])) {\n\
               return reject('unexpected molt source labels: ' + JSON.stringify(src));\n\
             }\n\
             return label(next(req), 'molted');\n\
             }\n",
        );
        std::fs::write(
            labeled_live.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['molt-retag']\n",
        )
        .unwrap();
        let molt_out = labeled_live
            .command_args(&["molt", "--model", "claude-sonnet-4-6", "retag"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        assert!(
            molt_out.status.success(),
            "{}",
            String::from_utf8_lossy(&molt_out.stderr)
        );
        let molt_rows = labeled_live.env.store().audit_rows().unwrap();
        let molt_replacement = molt_rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("saved-launch") && row.epoch == 1)
            .expect("override molt replacement row");
        assert_eq!(
            molt_replacement.labels,
            ["molted"].into_iter().map(str::to_owned).collect()
        );
        assert!(molt_replacement.middleware.is_none());
        assert!(
            !rimz::harness::assist_log::recent(&labeled_live.env.rimz_home().join("logs"), None)
                .iter()
                .any(|entry| matches!(
                    entry.assist,
                    rimz::harness::assist_log::Assist::MiddlewareChange { .. }
                ))
        );

        let closed_labeled = Fixture::new(
            LaunchParams {
                labels: initial_labels.clone(),
                ..Default::default()
            },
            false,
            None,
        );
        let closed_cfg = closed_labeled.env.rimz_home().join("config.toml");
        std::fs::write(&closed_cfg, "[agents]\nisolation = 'host'\n").unwrap();
        let resume_out = closed_labeled.output("@bright-otter");
        assert!(
            resume_out.status.success(),
            "{}",
            String::from_utf8_lossy(&resume_out.stderr)
        );
        assert_eq!(
            closed_labeled.request().identity.params.labels,
            initial_labels
        );

        write_launch_middleware(
            &closed_labeled.env,
            "fork-drop",
            "export default function (req, ctx, next) {\n\
             const src = ctx.seat.source;\n\
             if (!src || JSON.stringify(src.labels) !== JSON.stringify(['acct:work', 'heavy'])) {\n\
               return reject('unexpected fork source labels: ' + JSON.stringify(src));\n\
             }\n\
             return next(req);\n\
             }\n",
        );
        std::fs::write(
            &closed_cfg,
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['fork-drop']\n",
        )
        .unwrap();
        let fork_drop_out = closed_labeled
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin-drop"])
            .bounded_output()
            .unwrap();
        assert!(
            fork_drop_out.status.success(),
            "{}",
            String::from_utf8_lossy(&fork_drop_out.stderr)
        );
        assert!(closed_labeled.request().identity.params.labels.is_empty());

        write_launch_middleware(
            &closed_labeled.env,
            "fork-retag",
            "export default function (req, ctx, next) {\n\
             const src = ctx.seat.source;\n\
             if (!src || JSON.stringify(src.labels) !== JSON.stringify(['acct:work', 'heavy'])) {\n\
               return reject('unexpected fork source labels: ' + JSON.stringify(src));\n\
             }\n\
             return label(next(req), 'forked');\n\
             }\n",
        );
        std::fs::write(
            &closed_cfg,
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['fork-retag']\n",
        )
        .unwrap();
        let fork_retag_out = closed_labeled
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin-retag"])
            .bounded_output()
            .unwrap();
        assert!(
            fork_retag_out.status.success(),
            "{}",
            String::from_utf8_lossy(&fork_retag_out.stderr)
        );
        let fork_retag_params = closed_labeled.request().identity.params;
        assert_eq!(
            fork_retag_params.labels,
            ["forked"].into_iter().map(str::to_owned).collect()
        );
        assert!(fork_retag_params.middleware.is_none());
        assert!(
            rimz::harness::assist_log::recent(&closed_labeled.env.rimz_home().join("logs"), None)
                .is_empty()
        );

        let refill_fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                labels: initial_labels.clone(),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &refill_fixture.env,
            "teams",
            "pair",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Pair.",
        );
        write_launch_middleware(
            &refill_fixture.env,
            "refill-tag",
            "export default (req, _ctx, next) => label(next(req), 'refilled');\n",
        );
        std::fs::write(
            refill_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['refill-tag']\n",
        )
        .unwrap();
        let refill_out = refill_fixture
            .command_args(&["pair", "--continue"])
            .bounded_output()
            .unwrap();
        assert!(
            refill_out.status.success(),
            "{}",
            String::from_utf8_lossy(&refill_out.stderr)
        );
        let refill_requests = all_exec_requests(&refill_fixture.trace());
        let planner = refill_requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("planner"))
            .expect("recorded planner seat");
        let coder = refill_requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("coder"))
            .expect("refilled coder seat");
        assert_eq!(planner.identity.params.labels, initial_labels);
        assert_eq!(
            coder.identity.params.labels,
            ["refilled"].into_iter().map(str::to_owned).collect()
        );
        assert!(coder.identity.params.middleware.is_none());
    }

    #[test]
    fn labeled_same_pane_and_off_kernel_origins_release_reservations_before_placement() {
        let reservation_files = |env: &Env| -> Vec<String> {
            let dir = env.rimz_home().join("launch-reservations");
            let Ok(entries) = std::fs::read_dir(dir) else {
                return Vec::new();
            };
            let mut names: Vec<String> = entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let name = entry.file_name().to_str()?.to_owned();
                    (!name.starts_with('.')).then_some(name)
                })
                .collect();
            names.sort();
            names
        };
        let start_labels = |env: &Env| -> Vec<Vec<String>> {
            let path = env.rimz_home().join("launch-starts/starts.jsonl");
            let Ok(raw) = std::fs::read_to_string(path) else {
                return Vec::new();
            };
            raw.lines()
                .filter(|line| !line.is_empty())
                .map(|line| {
                    let value: serde_json::Value = serde_json::from_str(line).unwrap();
                    serde_json::from_value(value["labels"].clone()).unwrap()
                })
                .collect()
        };

        let same_pane = Fixture::new(LaunchParams::default(), false, None);
        let probe_dir = same_pane.env.home_root.join("same-pane-bin");
        let observed_file = same_pane.env.home_root.join("same-pane-reservations.txt");
        std::fs::create_dir_all(&probe_dir).unwrap();
        let claude_probe = probe_dir.join("claude");
        std::fs::write(
            &claude_probe,
            format!(
                "#!/bin/sh\n\
                 res_dir=\"$RIMZ_HOME/launch-reservations\"\n\
                 if [ -d \"$res_dir\" ]; then\n\
                   ls -A \"$res_dir\" > {:?}\n\
                 else\n\
                   : > {:?}\n\
                 fi\n\
                 exit 0\n",
                observed_file, observed_file
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&claude_probe, std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        write_launch_middleware(
            &same_pane.env,
            "tag-same",
            "export default (req, _ctx, next) => label(next(req), 'in-place');\n",
        );
        std::fs::write(
            same_pane.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag-same']\n",
        )
        .unwrap();
        let same_pane_out = same_pane
            .command_args(&["worker"])
            .env("PATH", path_with_front(&probe_dir))
            .env("ZELLIJ_PANE_ID", "1")
            .bounded_output()
            .unwrap();
        assert!(
            same_pane_out.status.success(),
            "same-pane launch failed:\n{}",
            String::from_utf8_lossy(&same_pane_out.stderr)
        );
        assert!(
            observed_file.exists(),
            "same-pane launch must exec the provider shim"
        );
        assert!(
            same_pane
                .env
                .rimz_home()
                .join("loops/throttle.lock")
                .exists(),
            "labeled same-pane launch must acquire throttle.lock to reserve"
        );
        let during_exec = std::fs::read_to_string(&observed_file).unwrap();
        assert!(
            during_exec.trim().is_empty(),
            "same-pane launch must release reservation before exec, found: {during_exec:?}"
        );
        assert!(reservation_files(&same_pane.env).is_empty());
        assert_eq!(start_labels(&same_pane.env), vec![vec!["in-place"]]);

        let fork_fixture = Fixture::new(LaunchParams::default(), false, None);
        write_launch_middleware(
            &fork_fixture.env,
            "tag-fork",
            "export default (req, _ctx, next) => label(next(req), 'forked');\n",
        );
        std::fs::write(
            fork_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag-fork']\n",
        )
        .unwrap();
        let fork_out = fork_fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
            .bounded_output()
            .unwrap();
        assert!(
            fork_out.status.success(),
            "{}",
            String::from_utf8_lossy(&fork_out.stderr)
        );
        assert!(
            fork_fixture
                .env
                .rimz_home()
                .join("loops/throttle.lock")
                .exists(),
            "labeled fork must acquire throttle.lock to reserve"
        );
        assert!(reservation_files(&fork_fixture.env).is_empty());
        assert_eq!(start_labels(&fork_fixture.env), vec![vec!["forked"]]);

        let fork_fail = Fixture::new(LaunchParams::default(), false, None);
        write_launch_middleware(
            &fork_fail.env,
            "tag-fork",
            "export default (req, _ctx, next) => label(next(req), 'forked');\n",
        );
        std::fs::write(
            fork_fail.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag-fork']\n",
        )
        .unwrap();
        let blocked_starts = fork_fail.env.rimz_home().join("launch-starts/starts.jsonl");
        std::fs::create_dir_all(&blocked_starts).unwrap();
        let fork_fail_out = fork_fail
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin-fail"])
            .bounded_output()
            .unwrap();
        let fork_fail_stderr = String::from_utf8_lossy(&fork_fail_out.stderr);
        assert!(
            !fork_fail_out.status.success(),
            "fork must fail when start append fails:\nstderr={fork_fail_stderr}"
        );
        assert!(
            fork_fail_stderr.contains(&blocked_starts.display().to_string()),
            "fork failure must name {}, got:\n{fork_fail_stderr}",
            blocked_starts.display()
        );

        let molt_fixture = Fixture::new(LaunchParams::default(), true, None);
        write_launch_middleware(
            &molt_fixture.env,
            "tag-molt",
            "export default (req, _ctx, next) => label(next(req), 'molted');\n",
        );
        std::fs::write(
            molt_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag-molt']\n",
        )
        .unwrap();
        let plain_molt = molt_fixture
            .command_args(&["molt", "plain handover"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        assert!(
            plain_molt.status.success(),
            "{}",
            String::from_utf8_lossy(&plain_molt.stderr)
        );
        assert!(
            !molt_fixture
                .env
                .rimz_home()
                .join("loops/throttle.lock")
                .exists(),
            "plain molt must not touch throttle.lock"
        );
        assert!(reservation_files(&molt_fixture.env).is_empty());
        assert!(
            !molt_fixture
                .env
                .rimz_home()
                .join("launch-starts/starts.jsonl")
                .exists(),
            "plain molt must not write a launch start record"
        );

        let override_molt_fixture = Fixture::new(LaunchParams::default(), true, None);
        write_launch_middleware(
            &override_molt_fixture.env,
            "tag-molt",
            "export default (req, _ctx, next) => label(next(req), 'molted');\n",
        );
        std::fs::write(
            override_molt_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag-molt']\n",
        )
        .unwrap();
        let override_molt = override_molt_fixture
            .command_args(&["molt", "--model", "claude-sonnet-4-6", "override handover"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        assert!(
            override_molt.status.success(),
            "{}",
            String::from_utf8_lossy(&override_molt.stderr)
        );
        assert!(
            override_molt_fixture
                .env
                .rimz_home()
                .join("loops/throttle.lock")
                .exists(),
            "labeled override molt must acquire throttle.lock to reserve"
        );
        assert!(reservation_files(&override_molt_fixture.env).is_empty());
        assert_eq!(
            start_labels(&override_molt_fixture.env),
            vec![vec!["molted"]]
        );

        let restart_fixture = Fixture::new(LaunchParams::default(), true, None);
        write_launch_middleware(
            &restart_fixture.env,
            "tag-restart",
            "export default (req, _ctx, next) => label(next(req), 'never');\n",
        );
        std::fs::write(
            restart_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag-restart']\n",
        )
        .unwrap();
        let restart_out = restart_fixture
            .command_args(&["restart", "@bright-otter"])
            .bounded_output()
            .unwrap();
        assert!(
            restart_out.status.success(),
            "{}",
            String::from_utf8_lossy(&restart_out.stderr)
        );
        assert!(
            !restart_fixture
                .env
                .rimz_home()
                .join("loops/throttle.lock")
                .exists(),
            "restart must not touch throttle.lock"
        );
        assert!(reservation_files(&restart_fixture.env).is_empty());
        assert!(
            !restart_fixture
                .env
                .rimz_home()
                .join("launch-starts/starts.jsonl")
                .exists(),
            "restart must not write a launch start record"
        );

        let plain_resume = Fixture::new(LaunchParams::default(), false, None);
        write_launch_middleware(
            &plain_resume.env,
            "tag-resume",
            "export default (req, _ctx, next) => label(next(req), 'never');\n",
        );
        std::fs::write(
            plain_resume.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag-resume']\n",
        )
        .unwrap();
        let plain_resume_out = plain_resume
            .command_args(&["resume", "saved"])
            .bounded_output()
            .unwrap();
        assert!(
            plain_resume_out.status.success(),
            "{}",
            String::from_utf8_lossy(&plain_resume_out.stderr)
        );
        assert!(
            !plain_resume
                .env
                .rimz_home()
                .join("launch-starts/starts.jsonl")
                .exists(),
            "plain resume must not write a launch start record"
        );

        let lane_fresh = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &lane_fresh.env,
            "teams",
            "pair",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Pair.",
        );
        write_launch_middleware(
            &lane_fresh.env,
            "tag-lane-fresh",
            "export default (req, _ctx, next) => label(next(req), 'lane-fresh');\n",
        );
        std::fs::write(
            lane_fresh.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['tag-lane-fresh']\n",
        )
        .unwrap();
        let lane_out = lane_fresh
            .command_args(&["resume", "saved", "--fresh"])
            .bounded_output()
            .unwrap();
        assert!(
            lane_out.status.success(),
            "{}",
            String::from_utf8_lossy(&lane_out.stderr)
        );
        assert!(
            lane_fresh
                .env
                .rimz_home()
                .join("loops/throttle.lock")
                .exists(),
            "labeled lane --fresh must acquire throttle.lock to reserve"
        );
        assert!(reservation_files(&lane_fresh.env).is_empty());
        assert_eq!(
            start_labels(&lane_fresh.env),
            vec![vec!["lane-fresh"], vec!["lane-fresh"]]
        );
    }

    #[test]
    fn lane_resume_non_fresh_ignores_unresolved_caller_env() {
        let fixture = Fixture::new(LaunchParams::default(), false, None);
        for args in [&["resume"][..], &["resume", "saved"][..]] {
            let output = fixture
                .command_args(args)
                .env("RIMZ_AGENT_KIND", "claude")
                .env("RIMZ_AGENT_ID", "foreign-room-agent")
                .bounded_output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?} failed with foreign caller env:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn continue_refill_preserves_harness_variant_when_middleware_edits_seat() {
        let env = Env::new();
        let cwd = env.project_root.join("checkout");
        let fixture = Fixture::at_cwd(
            env,
            cwd,
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                record: Some(Box::default()),
                ..Default::default()
            },
            false,
            None,
            "opencode",
        );
        write_definition(
            &fixture.env,
            "agents",
            "worker",
            "description: Worker\nharness: opencode\nmode: ask",
            "Work.",
        );
        write_definition(
            &fixture.env,
            "teams",
            "pair",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Pair.",
        );
        write_launch_middleware(
            &fixture.env,
            "set-yolo",
            "export default function (req, _ctx, next) {\n\
             return next({ ...req, mode: 'yolo' });\n\
             }\n",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['set-yolo']\n",
        )
        .unwrap();
        let output = fixture
            .command_args(&["pair", "--continue", "--harness", "opencode-mini"])
            .bounded_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let requests = all_exec_requests(&fixture.trace());
        let coder = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("coder"))
            .expect("coder seat");
        let ExecAction::Launch { extra_args, .. } = &coder.action else {
            panic!("expected fresh launch for coder, got {:?}", coder.action);
        };
        assert_eq!(
            extra_args.first().map(String::as_str),
            Some("mini"),
            "variant arg dropped: {extra_args:?}"
        );
        assert_eq!(
            coder
                .identity
                .params
                .record
                .as_deref()
                .and_then(|record| record.harness.as_deref()),
            Some("opencode-mini")
        );
    }

    #[test]
    fn fork_and_override_molt_expose_public_repo_profile_name_and_resolve_repo_rewrites() {
        let write_repo_profiles = |env: &Env| {
            let agents_dir = env.project_root.join(".rimz/agents");
            std::fs::create_dir_all(&agents_dir).unwrap();
            std::fs::write(
                agents_dir.join("reviewer.md"),
                "---\ndescription: Reviewer\nharness: claude\nmodel: sonnet\nmode: ask\ntools: []\n---\nReview.\n",
            )
            .unwrap();
            std::fs::write(
                agents_dir.join("auditor.md"),
                "---\ndescription: Auditor\nharness: claude\nmodel: opus\nmode: ask\ntools: []\n---\nAudit.\n",
            )
            .unwrap();
            rimz::trust::grant_with_roots(&env.project_root, &env.rimz_home()).unwrap();
        };

        let fork_fixture = Fixture::new(
            LaunchParams {
                profile: Some("~reviewer".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_repo_profiles(&fork_fixture.env);
        write_launch_middleware(
            &fork_fixture.env,
            "to-auditor",
            "export default function (req, ctx, next) {\n\
             if (req.profile !== 'reviewer' || ctx.seat.source?.profile !== 'reviewer') {\n\
               return reject('expected public repo name ' + JSON.stringify({ req: req.profile, src: ctx.seat.source?.profile }));\n\
             }\n\
             return next({ ...req, profile: 'auditor' });\n\
             }\n",
        );
        std::fs::write(
            fork_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['to-auditor']\n",
        )
        .unwrap();
        let fork_out = fork_fixture
            .command_args(&["fork", "@bright-otter", "--new-tab", "--name", "twin"])
            .bounded_output()
            .unwrap();
        let fork_stderr = String::from_utf8_lossy(&fork_out.stderr);
        assert!(fork_out.status.success(), "{fork_stderr}");
        let fork_req = fork_fixture.request();
        assert_eq!(
            fork_req.identity.params.profile.as_deref(),
            Some("~auditor")
        );
        assert_eq!(fork_req.identity.params.model.as_deref(), Some("opus"));
        assert!(fork_req.identity.resume_model_override);

        let molt_fixture = Fixture::new(
            LaunchParams {
                profile: Some("~reviewer".into()),
                ..Default::default()
            },
            true,
            None,
        );
        write_repo_profiles(&molt_fixture.env);
        write_launch_middleware(
            &molt_fixture.env,
            "to-auditor",
            "export default function (req, ctx, next) {\n\
             if (req.profile !== 'reviewer' || ctx.seat.source?.profile !== 'reviewer') {\n\
               return reject('expected public repo name ' + JSON.stringify({ req: req.profile, src: ctx.seat.source?.profile }));\n\
             }\n\
             return next({ ...req, profile: 'auditor' });\n\
             }\n",
        );
        std::fs::write(
            molt_fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[middleware]\nlaunch = ['to-auditor']\n",
        )
        .unwrap();
        let molt_out = molt_fixture
            .command_args(&["molt", "--effort", "high", "continue the work"])
            .env("RIMZ_AGENT_KIND", "claude")
            .env("RIMZ_AGENT_ID", "saved-launch")
            .bounded_output()
            .unwrap();
        let molt_stderr = String::from_utf8_lossy(&molt_out.stderr);
        assert!(molt_out.status.success(), "{molt_stderr}");
        let rows = molt_fixture.env.store().audit_rows().unwrap();
        let replacement = rows
            .iter()
            .find(|row| row.launch_id.as_deref() == Some("saved-launch") && row.epoch == 1)
            .expect("molt replacement row");
        assert_eq!(replacement.profile.as_deref(), Some("~auditor"));
        assert_eq!(replacement.model.as_deref(), Some("opus"));
    }

    #[test]
    fn lane_resume_rechecks_live_members_after_middleware_hold_wait() {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        let fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &fixture.env,
            "teams",
            "pair",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Pair.",
        );
        let mw_path = write_launch_middleware(
            &fixture.env,
            "gate",
            "export default function () { return hold('waiting on concurrent restore', { key: 'a5-lane' }); }\n",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[throttle]\nwait-timeout = '15s'\n[middleware]\nlaunch = ['gate']\n",
        )
        .unwrap();

        let mut child = fixture
            .command_args(&["resume", "saved"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader_thread = std::thread::spawn(move || {
            let mut lines = String::new();
            let mut signaled = false;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !signaled && line.contains("rimz: waiting to start:") {
                    signaled = true;
                    let _ = tx.send(());
                }
                lines.push_str(&line);
                lines.push('\n');
            }
            lines
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("lane resume did not enter hold wait");

        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let store = fixture.env.store();
        let owner = rimz::store::runtime::current_process_owner(
            rimz::pane::RuntimeOwnerKind::Agent,
            SESSION,
        );
        let mut live_obs =
            AgentLifecycleObservation::new(Some(SESSION.into()), LifecycleSignal::Registered);
        live_obs.runtime_owner = Some(owner);
        live_obs.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_2"));
        live_obs.transcript_path = Some(fixture.transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "SessionStart",
                &live_obs,
            ))
            .unwrap();
        std::fs::write(
            &mw_path,
            "export default function (req, _ctx, next) { return next(req); }\n",
        )
        .unwrap();

        let status = child.wait().unwrap();
        let stderr_text = reader_thread.join().unwrap();
        assert!(status.success(), "{stderr_text}");
        assert!(
            !fixture.trace().contains("action\tnew-tab"),
            "live team after hold wait must not open duplicate tab:\n{}",
            fixture.trace()
        );
    }

    #[test]
    fn continue_refill_repicks_tier_after_middleware_hold_wait() {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        let fixture = Fixture::new(
            LaunchParams {
                team: Some("pair".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &fixture.env,
            "agents",
            "tiered_coder",
            "description: Tiered coder\ntier: senior\nmode: ask\ntools: []",
            "Code.",
        );
        write_definition(
            &fixture.env,
            "teams",
            "pair",
            "description: Pair\nleader: planner\nstages: [Plan, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: coder, profile: tiered_coder, owns: [Build]}",
            "Pair.",
        );
        let mw_path = write_launch_middleware(
            &fixture.env,
            "gate",
            "export default function () { return hold('waiting on tier shift', { key: 'a5-tier' }); }\n",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[tiers]\njunior = ['sol']\nsenior = ['opus', 'sonnet']\n[throttle]\nwait-timeout = '15s'\n[middleware]\nlaunch = ['gate']\n",
        )
        .unwrap();

        let mut child = fixture
            .command_args(&["pair", "--continue"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader_thread = std::thread::spawn(move || {
            let mut lines = String::new();
            let mut signaled = false;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !signaled && line.contains("rimz: waiting to start:") {
                    signaled = true;
                    let _ = tx.send(());
                }
                lines.push_str(&line);
                lines.push('\n');
            }
            lines
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("continue refill did not enter hold wait");

        fixture
            .env
            .publish_rate_limits(&rimz::agents::RateLimitsCache {
                entries: [(
                    rimz::ids::LoginKey::default_for(AgentKind::new_unchecked("claude")).into(),
                    rimz::agents::RateLimitCacheEntry {
                        limits: rimz::agents::AgentRateLimits {
                            windows: vec![rimz::agents::RateLimitWindow {
                                scope: Some(rimz::agents::RateLimitWindowScope {
                                    id: "model:opus".into(),
                                    label: "opus".into(),
                                }),
                                used_percentage: Some(100),
                                resets_at: Some(
                                    jiff::Timestamp::now() + jiff::SignedDuration::from_secs(3600),
                                ),
                                duration_mins: Some(10080),
                                ..Default::default()
                            }],
                        },
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            });
        std::fs::write(
            &mw_path,
            "export default function (req, _ctx, next) { return next(req); }\n",
        )
        .unwrap();

        let status = child.wait().unwrap();
        let stderr_text = reader_thread.join().unwrap();
        assert!(status.success(), "{stderr_text}");
        let requests = all_exec_requests(&fixture.trace());
        let coder = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("coder"))
            .expect("coder seat");
        let tier = coder.identity.params.tier.as_ref().expect("tier stamp");
        assert_eq!(tier.model, "sonnet");
        assert_eq!(tier.skipped[0].model, "opus");
    }

    fn record_closed_team_member(
        fixture: &Fixture,
        team: &str,
        role: &str,
        session_id: &str,
        launch_id: &str,
        name: &str,
        pane_id: &str,
    ) {
        let workspace = fixture.env.resolve_workspace(&fixture.env.project_root);
        let store = fixture.env.store();
        let transcript = fixture.cwd.join(format!("{session_id}.jsonl"));
        std::fs::write(&transcript, "{}\n").unwrap();
        store
            .append_event(&EventEnvelope::agent_launched(
                workspace.workspace_id.clone(),
                &workspace.session_name,
                &AgentKind::new_unchecked("claude"),
                AgentLaunchPayload {
                    system_prompt_digest: None,
                    agent_id: session_id.into(),
                    launch_id: Some(launch_id.into()),
                    agent_name: name.into(),
                    agent_name_explicit: true,
                    launch: LaunchParams {
                        profile: Some("worker".into()),
                        team: Some(team.into()),
                        role: Some(role.into()),
                        lane: Some(crate::common::wait::stamped_lane(
                            &fixture.env,
                            &fixture.cwd,
                            "saved",
                        )),
                        mode: Some(PermissionMode::Auto),
                        isolation: Some(rimz::config::Isolation::Host),
                        record: Some(rimz::agents::LaunchRecord::replay_or_new(
                            None,
                            Some("sonnet"),
                            None,
                            None,
                        )),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: None,
                    pane_id: Some(PaneId::from_parts(MuxName::Zellij, pane_id)),
                    runtime_owner: None,
                    worktree_path: Some(fixture.cwd.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ))
            .unwrap();
        let mut observation =
            AgentLifecycleObservation::new(Some(session_id.into()), LifecycleSignal::Ended);
        observation.transcript_path = Some(transcript.display().to_string());
        store
            .append_event(&EventEnvelope::agent_lifecycle(
                workspace.workspace_id,
                &workspace.session_name,
                "claude",
                "SessionEnd",
                &observation,
            ))
            .unwrap();
    }

    #[test]
    fn lane_resume_replans_when_member_state_changes_during_hold_wait_with_fresh_seats_remaining() {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        let fixture = Fixture::new(
            LaunchParams {
                team: Some("trio".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &fixture.env,
            "teams",
            "trio",
            "description: Trio\nleader: planner\nstages: [Plan, Review, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: reviewer, profile: worker, owns: [Review]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Trio.",
        );
        let mw_path = write_launch_middleware(
            &fixture.env,
            "gate",
            "export default function () { return hold('lane-wait-1', { key: 'g8-lane-1' }); }\n",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[throttle]\nwait-timeout = '15s'\n[middleware]\nlaunch = ['gate']\n",
        )
        .unwrap();

        let mut child = fixture
            .command_args(&["resume", "saved"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx1, rx1) = std::sync::mpsc::channel();
        let (tx2, rx2) = std::sync::mpsc::channel();
        let reader_thread = std::thread::spawn(move || {
            let mut lines = String::new();
            let mut saw1 = false;
            let mut saw2 = false;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !saw1 && line.contains("lane-wait-1") {
                    saw1 = true;
                    let _ = tx1.send(());
                }
                if !saw2 && line.contains("lane-wait-2") {
                    saw2 = true;
                    let _ = tx2.send(());
                }
                lines.push_str(&line);
                lines.push('\n');
            }
            lines
        });
        rx1.recv_timeout(std::time::Duration::from_secs(10))
            .expect("lane resume did not enter first hold wait");

        record_closed_team_member(
            &fixture,
            "trio",
            "reviewer",
            "reviewer-session",
            "reviewer-launch",
            "keen-heron",
            "terminal_3",
        );
        std::fs::write(
            &mw_path,
            "export default function (req, ctx, next) { if (ctx.launch.seats.length === 1) { return hold('lane-wait-2', { key: 'g8-lane-2' }); } return next(req); }\n",
        )
        .unwrap();

        rx2.recv_timeout(std::time::Duration::from_secs(10))
            .expect("lane resume did not re-plan and enter second hold wait");

        record_closed_team_member(
            &fixture,
            "trio",
            "planner",
            "planner-session-2",
            "planner-launch-2",
            "bright-otter",
            "terminal_4",
        );
        std::fs::write(
            &mw_path,
            "export default function (req, _ctx, next) { return next(req); }\n",
        )
        .unwrap();

        let status = child.wait().unwrap();
        let stderr_text = reader_thread.join().unwrap();
        assert!(status.success(), "{stderr_text}");
        assert!(stderr_text.contains("lane-wait-1"), "{stderr_text}");
        assert!(stderr_text.contains("lane-wait-2"), "{stderr_text}");
        let requests = all_exec_requests(&fixture.trace());
        assert_eq!(requests.len(), 3, "{requests:?}");
        let planner = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("planner"))
            .expect("planner seat");
        let reviewer = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("reviewer"))
            .expect("reviewer seat");
        let coder = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("coder"))
            .expect("coder seat");
        assert!(
            matches!(&planner.action, ExecAction::Resume { session_id, .. } if session_id == "planner-session-2"),
            "planner must resume latest session after wait 2: {planner:?}"
        );
        assert!(
            matches!(&reviewer.action, ExecAction::Resume { session_id, .. } if session_id == "reviewer-session"),
            "reviewer must resume session recorded during wait 1: {reviewer:?}"
        );
        assert!(
            matches!(&coder.action, ExecAction::Launch { .. }),
            "coder must stay fresh: {coder:?}"
        );
    }

    #[test]
    fn continue_resume_replans_when_resumed_member_changes_during_hold_wait_and_loops_on_second_wait()
     {
        use std::io::{BufRead, BufReader};
        use std::process::Stdio;

        let fixture = Fixture::new(
            LaunchParams {
                team: Some("trio".into()),
                role: Some("planner".into()),
                ..Default::default()
            },
            false,
            None,
        );
        write_definition(
            &fixture.env,
            "teams",
            "trio",
            "description: Trio\nleader: planner\nstages: [Plan, Review, Build]\nroles:\n  - {role: planner, profile: worker, owns: [Plan]}\n  - {role: reviewer, profile: worker, owns: [Review]}\n  - {role: coder, profile: worker, owns: [Build]}",
            "Trio.",
        );
        let mw_path = write_launch_middleware(
            &fixture.env,
            "gate",
            "export default function () { return hold('continue-wait-1', { key: 'g8-cont-1' }); }\n",
        );
        std::fs::write(
            fixture.env.rimz_home().join("config.toml"),
            "[agents]\nisolation = 'host'\n[throttle]\nwait-timeout = '15s'\n[middleware]\nlaunch = ['gate']\n",
        )
        .unwrap();

        let mut child = fixture
            .command_args(&["trio", "--continue"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx1, rx1) = std::sync::mpsc::channel();
        let (tx2, rx2) = std::sync::mpsc::channel();
        let reader_thread = std::thread::spawn(move || {
            let mut lines = String::new();
            let mut saw1 = false;
            let mut saw2 = false;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !saw1 && line.contains("continue-wait-1") {
                    saw1 = true;
                    let _ = tx1.send(());
                }
                if !saw2 && line.contains("continue-wait-2") {
                    saw2 = true;
                    let _ = tx2.send(());
                }
                lines.push_str(&line);
                lines.push('\n');
            }
            lines
        });
        rx1.recv_timeout(std::time::Duration::from_secs(10))
            .expect("continue resume did not enter first hold wait");

        record_closed_team_member(
            &fixture,
            "trio",
            "reviewer",
            "reviewer-session",
            "reviewer-launch",
            "keen-heron",
            "terminal_3",
        );
        std::fs::write(
            &mw_path,
            "export default function (req, ctx, next) { if (ctx.launch.seats.length === 1) { return hold('continue-wait-2', { key: 'g8-cont-2' }); } return next(req); }\n",
        )
        .unwrap();

        rx2.recv_timeout(std::time::Duration::from_secs(10))
            .expect("continue resume did not re-plan and enter second hold wait");

        record_closed_team_member(
            &fixture,
            "trio",
            "planner",
            "planner-session-2",
            "planner-launch-2",
            "bright-otter",
            "terminal_4",
        );
        std::fs::write(
            &mw_path,
            "export default function (req, _ctx, next) { return next(req); }\n",
        )
        .unwrap();

        let status = child.wait().unwrap();
        let stderr_text = reader_thread.join().unwrap();
        assert!(status.success(), "{stderr_text}");
        assert!(stderr_text.contains("continue-wait-1"), "{stderr_text}");
        assert!(stderr_text.contains("continue-wait-2"), "{stderr_text}");
        let requests = all_exec_requests(&fixture.trace());
        assert_eq!(requests.len(), 3, "{requests:?}");
        let planner = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("planner"))
            .expect("planner seat");
        let reviewer = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("reviewer"))
            .expect("reviewer seat");
        let coder = requests
            .iter()
            .find(|req| req.identity.params.role.as_deref() == Some("coder"))
            .expect("coder seat");
        assert!(
            matches!(&planner.action, ExecAction::Resume { session_id, .. } if session_id == "planner-session-2"),
            "planner must resume latest session after wait 2: {planner:?}"
        );
        assert!(
            matches!(&reviewer.action, ExecAction::Resume { session_id, .. } if session_id == "reviewer-session"),
            "reviewer must resume session recorded during wait 1: {reviewer:?}"
        );
        assert!(
            matches!(&coder.action, ExecAction::Launch { .. }),
            "coder must stay fresh: {coder:?}"
        );
    }
}

#[test]
fn resumes_an_agent_stamped_in_the_real_rollup() {
    // The regression case: under the old session-name filter this rollup yields
    // an empty plan because every fold-built pane carries an empty session_name.
    let h = Harness::new();
    let obs = registered(
        "sess-claude",
        "warm-drift",
        "terminal_3",
        "/repo/feature",
        "feature",
    );
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &obs))
        .expect("append");

    let plan = plan_from_rollup(&h);
    assert_eq!(
        plan.tabs.len(),
        1,
        "the stamped agent is resumed from the real fold"
    );
    assert_eq!(
        single_column(&plan.tabs[0]),
        vec![resume_argv(&h, "claude", "sess-claude", "warm-drift")]
    );
    assert_eq!(plan.tabs[0].label, "claude");
}

#[test]
fn plan_resume_skips_an_undeclared_account_and_keeps_a_declared_standalone_stamp() {
    let h = Harness::new();
    let mut obs = registered(
        "sess-claude",
        "warm-drift",
        "terminal_3",
        "/repo/feature",
        "feature",
    );
    obs.launch.login = Some("personal".parse().expect("login name"));
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &obs))
        .expect("append");

    // When `personal` is not declared, recovery skips it as AccountUnavailable and names the fix.
    let plan = plan_from_rollup(&h);

    assert!(
        plan.tabs.is_empty(),
        "an undeclared recorded account never falls back to the room's account"
    );
    assert_eq!(
        plan.skipped,
        [rimz::harness::resume::ResumeSkip {
            label: "claude:feature".to_owned(),
            reason: rimz::harness::resume::ResumeSkipReason::AccountUnavailable,
        }]
    );
    assert_eq!(plan.warnings.len(), 1);
    assert!(
        plan.warnings[0].contains("personal")
            && plan.warnings[0].contains("rimz accounts add claude personal")
            && !plan.warnings[0].contains("--account")
            && !plan.warnings[0].contains("accounts use"),
        "{:?}",
        plan.warnings
    );

    // When `personal` is declared (even standalone while the room is on `default`), recovery keeps
    // it.
    let projection = h
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("audit projection");
    let accounts: rimz::config::AccountsConfig = toml::from_str(
        "[claude.personal]\nhome = '/srv/claude-personal'\nhistory = 'standalone'\n",
    )
    .unwrap();
    let plan = rimz::harness::resume::plan_resume(
        &projection.agents,
        &projection.ended,
        rimz::harness::resume::ResumeContext {
            in_place: false,
            project_root: None,
            workspace_id: &h.workspace_id,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: h.store.runtime_paths(),
            profiles: &rimz::config::ProfilesConfig::default(),
            subagent_profiles: &rimz::config::ProfilesConfig::default(),
            selection: &rimz::config::Selection::default(),
            max: rimz::config::ResumeConfig::default().max,
            accounts: &accounts,
        },
        |_| true,
        |_| true,
    );
    assert_eq!(plan.skipped, []);
    assert_eq!(plan.tabs.len(), 1);
    let argv = &single_column(&plan.tabs[0])[0];
    let payload = argv
        .windows(2)
        .find_map(|pair| (pair[0] == "--request-file").then_some(pair[1].as_str()))
        .unwrap();
    let request = rimz::harness::launch::decode_exec_request(
        &argv[3],
        None,
        &std::fs::read_to_string(payload).unwrap(),
    )
    .unwrap();
    assert_eq!(
        request
            .identity
            .params
            .login
            .as_ref()
            .map(|login| login.as_str()),
        Some("personal")
    );
}

#[test]
fn resume_replays_role_and_team() {
    let h = Harness::new();
    let mut obs = registered(
        "sess-claude",
        "warm-drift",
        "terminal_3",
        "/repo/feature",
        "feature",
    );
    obs.launch.role = Some("planner".to_owned());
    obs.launch.team = Some("forge".to_owned());
    obs.launch.profile = Some("claude-planner".to_owned());
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &obs))
        .expect("append");

    let plan = plan_from_rollup(&h);
    assert_eq!(plan.tabs.len(), 1);
    let commands = single_column(&plan.tabs[0]);
    assert_eq!(commands.len(), 1);
    let request = decode_exec_request(&commands[0]);
    assert_eq!(
        request.action,
        ExecAction::Resume {
            session_id: "sess-claude".to_owned(),
            extra_args: vec!["--permission-mode".to_owned(), "auto".to_owned()],
        }
    );
    assert_eq!(request.identity.name.as_deref(), Some("warm-drift"));
    assert_eq!(
        request.identity.params.profile.as_deref(),
        Some("claude-planner")
    );
    assert_eq!(request.identity.params.role.as_deref(), Some("planner"));
    assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
    assert_eq!(
        request.identity.params.mode,
        Some(rimz::agents::PermissionMode::Auto)
    );
    assert!(request.close_pane_on_exit);
}

#[test]
fn two_same_kind_agents_in_one_worktree_each_resume_their_own_pane() {
    // Two Claude sessions running side by side in one worktree, on distinct
    // panes. The fold keeps both stamped agents; resume keys on the pane, so
    // both come back — the `(kind, worktree, branch)` dedup used to collapse
    // them to one.
    let h = Harness::new();
    let first = registered("sess-a", "lane-a", "terminal_3", "/repo/shared", "main");
    let second = registered("sess-b", "lane-b", "terminal_4", "/repo/shared", "main");
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &first))
        .expect("append first");
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &second))
        .expect("append second");

    let plan = plan_from_rollup(&h);
    assert_eq!(
        plan.tabs.len(),
        2,
        "two concurrent same-kind agents in one worktree each get their own resume tab"
    );
    for tab in &plan.tabs {
        assert_eq!(tab.label, "claude");
        assert_eq!(single_column(tab).len(), 1);
    }
}

#[test]
fn a_relaunch_reusing_one_pane_resumes_only_the_newest() {
    // Sequential relaunch in place: a second session re-used the first's pane.
    // The audit fold keeps both stamped agents (it never collapses across
    // agent ids), so resume must dedup by pane and seed exactly one.
    let h = Harness::new();
    let older = registered("sess-old", "ember", "terminal_3", "/repo/work", "main");
    let newer = registered("sess-new", "ember", "terminal_3", "/repo/work", "main");
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &older))
        .expect("append older");
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &newer))
        .expect("append newer");

    let plan = plan_from_rollup(&h);
    assert_eq!(
        plan.tabs.len(),
        1,
        "a relaunch sharing a pane resumes a single seed, not a ghost double"
    );
}

#[test]
fn a_rebirth_boundary_clears_a_prior_stamp_but_keeps_the_session_resumable() {
    // The pane stamp recorded before the boundary names a dead pane, so the
    // fold clears it. Durable provider identity still seeds explicit lane
    // resume after the pane numbering has been retired.
    let h = Harness::new();
    let obs = registered("sess-old", "old-ember", "terminal_3", "/repo/old", "old");
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &obs))
        .expect("append agent");
    h.store
        .append_event(&EventEnvelope::session_rebirth(
            h.workspace_id.clone(),
            "rimz-test",
        ))
        .expect("append rebirth");

    let plan = plan_from_rollup(&h);
    assert_eq!(
        single_column(&plan.tabs[0]),
        vec![resume_argv(&h, "claude", "sess-old", "old-ember")]
    );
}

#[test]
fn soft_reset_preserves_dead_paneless_resume_identity() {
    let h = Harness::new();
    std::fs::write(h.store.paths().cache_dir.join("dead-reap.stamp"), b"")
        .expect("defer dead-owner reap");
    let mut planner = registered(
        "sess-planner",
        "warm-drift",
        "terminal_3",
        "/repo/feature",
        "feature",
    );
    planner.agent_pid = Some(u32::MAX);
    planner.launch.role = Some("planner".to_owned());
    planner.launch.team = Some("forge".to_owned());
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &planner))
        .expect("append dead-owner agent");
    h.store
        .append_event(&EventEnvelope::session_rebirth(
            h.workspace_id.clone(),
            "rimz-test",
        ))
        .expect("retire pane stamps");

    h.store.reset_records(false).expect("soft reset");
    let projection = h
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("audit projection");
    let preserved = projection
        .agents
        .iter()
        .find(|agent| agent.agent_id == "sess-planner")
        .expect("soft reset kept durable identity");
    assert!(preserved.pane.is_none());
    assert_eq!(preserved.role.as_deref(), Some("planner"));
    assert_eq!(preserved.team.as_deref(), Some("forge"));

    let plan = rimz::harness::resume::plan_resume(
        &projection.agents,
        &projection.ended,
        rimz::harness::resume::ResumeContext {
            in_place: false,
            project_root: None,
            workspace_id: &h.workspace_id,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: h.store.runtime_paths(),
            profiles: &rimz::config::ProfilesConfig::default(),
            subagent_profiles: &rimz::config::ProfilesConfig::default(),
            selection: &rimz::config::Selection::default(),
            max: rimz::config::ResumeConfig::default().max,
            accounts: &rimz::config::AccountsConfig::default(),
        },
        |_| true,
        |_| true,
    );
    assert_eq!(plan.tabs.len(), 1);
    let commands = single_column(&plan.tabs[0]);
    let command = &commands[0];
    let request = decode_exec_request(command);
    assert!(matches!(
        request.action,
        ExecAction::Resume { ref session_id, .. } if session_id == "sess-planner"
    ));
    assert_eq!(request.identity.params.role.as_deref(), Some("planner"));
    assert_eq!(request.identity.params.team.as_deref(), Some("forge"));
}

#[test]
fn a_stamp_after_the_rebirth_boundary_survives_and_is_resumed() {
    // A resumed agent re-stamps its new pane after the boundary; that fresh stamp
    // survives the fold's clear, so the next rebirth brings it back. This is what
    // keeps recovery working across repeated reboots.
    let h = Harness::new();
    let before = registered(
        "sess-codex",
        "calm-harbor",
        "terminal_3",
        "/repo/work",
        "work",
    );
    h.store
        .append_event(&lifecycle(&h, "codex", "SessionStart", &before))
        .expect("append pre-boundary");
    h.store
        .append_event(&EventEnvelope::session_rebirth(
            h.workspace_id.clone(),
            "rimz-test",
        ))
        .expect("append rebirth");
    // Same agent id, a fresh pane id (panes renumber on rebirth), after the boundary.
    let after = registered(
        "sess-codex",
        "calm-harbor",
        "terminal_1",
        "/repo/work",
        "work",
    );
    h.store
        .append_event(&lifecycle(&h, "codex", "SessionStart", &after))
        .expect("append post-boundary");

    let plan = plan_from_rollup(&h);
    assert_eq!(plan.tabs.len(), 1, "the post-boundary re-stamp is resumed");
    assert_eq!(
        single_column(&plan.tabs[0]),
        vec![resume_argv(&h, "codex", "sess-codex", "calm-harbor")]
    );
}

#[test]
fn an_agent_ended_trace_is_not_resumed() {
    let h = Harness::new();
    let obs = registered(
        "sess-claude",
        "warm-drift",
        "terminal_3",
        "/repo/work",
        "work",
    );
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &obs))
        .expect("append start");
    let ended = AgentLifecycleObservation::new(Some("sess-claude".into()), LifecycleSignal::Ended);
    h.store
        .append_event(&lifecycle(&h, "claude", "rimz.agent-ended", &ended))
        .expect("append ended");

    let plan = plan_from_rollup(&h);
    assert!(
        plan.tabs.is_empty(),
        "rebirth auto-resume excludes ended agents"
    );
}

#[test]
fn missing_worktree_candidate_is_stamped_ended_not_reported() {
    let h = Harness::new();
    let obs = registered(
        "sess-claude",
        "warm-drift",
        "terminal_3",
        "/repo/gone",
        "gone",
    );
    h.store
        .append_event(&lifecycle(&h, "claude", "SessionStart", &obs))
        .expect("append start");
    let projection = h
        .store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("audit projection");
    let plan = rimz::harness::resume::plan_resume(
        &projection.agents,
        &projection.ended,
        rimz::harness::resume::ResumeContext {
            in_place: false,
            project_root: None,
            workspace_id: &h.workspace_id,
            rimz_bin: Path::new("/bin/rimz"),
            runtime: h.store.runtime_paths(),
            profiles: &rimz::config::ProfilesConfig::default(),
            subagent_profiles: &rimz::config::ProfilesConfig::default(),
            selection: &rimz::config::Selection::default(),
            max: rimz::config::ResumeConfig::default().max,
            accounts: &rimz::config::AccountsConfig::default(),
        },
        |_| false,
        |_| true,
    );
    assert!(plan.tabs.is_empty());
    assert!(plan.skipped.is_empty());
    assert_eq!(
        plan.agents_to_end,
        vec![(
            rimz::ids::AgentKind::new_unchecked("claude"),
            "sess-claude".into()
        )]
    );

    let ended = AgentLifecycleObservation::new(Some("sess-claude".into()), LifecycleSignal::Ended);
    h.store
        .append_event(&lifecycle(&h, "claude", "rimz.worktree-gone", &ended))
        .expect("append end observation");
    assert!(
        plan_from_rollup(&h).tabs.is_empty(),
        "a follow-up rebirth plan sees the durable end stamp"
    );
}

#[cfg(unix)]
#[test]
fn closed_lane_restore_opens_freshest_first_and_focuses_only_the_lead_tab() {
    use crate::common::room::seed_live_zellij_room;
    use crate::common::{CommandTimeoutExt, Env};
    use rimz::agents::PermissionMode;
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState};

    let env = Env::new();
    env.install_agent_hooks("claude");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for profile in ["newest", "middle", "oldest"] {
        crate::common::write_definition(
            &env,
            "agents",
            profile,
            &format!("description: {profile}\nharness: claude\nmode: ask\ntools: []"),
            "Work.",
        );
    }
    let shim = crate::common::write_env_dump_shim(&env, "claude");
    let shell = crate::common::write_fake_login_shell(&env, "resume-shell", &[]);
    let workspace = env.resolve_workspace(&env.project_root);
    let store = env.store();
    store.record_workspace(&workspace).unwrap();

    // Seed three closed trunk agents with strictly ordered activity timestamps
    // (oldest, middle, newest) plus one live agent in another lane to act as
    // an agent caller for the agent-caller focus case.
    let now = jiff::Timestamp::now();
    let trunk_lane = rimz::worktree::own_lane(&env.project_root, &env.project_root);
    for (id, name, profile, secs_ago) in [
        ("sess-oldest", "old-one", "oldest", 30_i64),
        ("sess-newest", "new-one", "newest", 5_i64),
        ("sess-middle", "mid-one", "middle", 15_i64),
    ] {
        let transcript = env.project_root.join(format!("{id}.jsonl"));
        std::fs::write(&transcript, "{}\n").unwrap();
        let when = now - jiff::SignedDuration::from_secs(secs_ago);
        let mut launched = EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            &AgentKind::new_unchecked("claude"),
            AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: id.into(),
                launch_id: Some(format!("launch-{id}").into()),
                agent_name: name.into(),
                agent_name_explicit: true,
                launch: LaunchParams {
                    profile: Some(profile.into()),
                    lane: Some(trunk_lane.clone()),
                    mode: Some(PermissionMode::Auto),
                    isolation: Some(rimz::config::Isolation::Host),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: None,
                pane_id: Some(PaneId::from_parts(
                    MuxName::Zellij,
                    format!("terminal_{secs_ago}"),
                )),
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: None,
                prompt: None,
                description: None,
            },
        );
        launched.timestamp = when;
        store.append_event(&launched).unwrap();

        let mut observation =
            AgentLifecycleObservation::new(Some(id.into()), LifecycleSignal::Ended);
        observation.transcript_path = Some(transcript.display().to_string());
        let mut ended = EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionEnd",
            &observation,
        );
        ended.timestamp = when;
        store.append_event(&ended).unwrap();
    }

    // One live agent in a separate named lane so the caller-is-agent check resolves.
    let caller_dir = env.project_root.join("caller-wt");
    std::fs::create_dir_all(&caller_dir).unwrap();
    let caller_owner = rimz::pane::RuntimeOwner::new(
        rimz::pane::RuntimeOwnerKind::Agent,
        "live-caller",
        env.agent_owner_pid(),
        None,
    );
    let mut caller_obs =
        AgentLifecycleObservation::new(Some("live-caller".into()), LifecycleSignal::Registered);
    caller_obs.agent_name = Some("caller".to_owned());
    caller_obs.pane_id = Some(PaneId::from_parts(MuxName::Zellij, "terminal_99"));
    caller_obs.runtime_owner = Some(caller_owner);
    caller_obs.worktree_path = Some(caller_dir.display().to_string());
    caller_obs.launch.lane = Some(crate::common::wait::stamped_lane(
        &env,
        &caller_dir,
        "other",
    ));
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            workspace.workspace_id.clone(),
            &workspace.session_name,
            "claude",
            "SessionStart",
            &caller_obs,
        ))
        .unwrap();

    seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let presence = env.home_root.join("presence.wasm");
    std::fs::write(&presence, b"test-presence").unwrap();

    let run_case = |tag: &str, extra_args: &[&str], agent_caller: bool| -> Vec<(String, bool)> {
        let trace = env.home_root.join(format!("lane-focus-{tag}.log"));
        let mut command = env.rimz();
        command
            .args(["--mux", "zellij", "agents", "resume", "root"])
            .args(extra_args)
            .envs(rimz::workspace::pin_env(
                &workspace.workspace_id,
                &env.project_root,
            ))
            .env("SHELL", &shell)
            .env("PATH", crate::common::path_with_front(&shim))
            .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
            .env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1")
            .env("RIMZ_TEST_ZELLIJ_LOG", &trace)
            .env("RIMZ_PRESENCE_PLUGIN", &presence)
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
                format!("{} [Created 1s ago]\n", workspace.session_name),
            )
            .env(
                "RIMZ_TEST_ZELLIJ_LIST_PANES",
                crate::common::room::MATERIALIZED_ROOM_PANES,
            )
            .env("ZELLIJ_SESSION_NAME", &workspace.session_name);
        if agent_caller {
            command
                .env(rimz::harness::launch::ENV_AGENT_KIND, "claude")
                .env(rimz::harness::launch::ENV_AGENT_ID, "live-caller");
        }
        let output = command.bounded_output().unwrap();
        assert!(
            output.status.success(),
            "{tag}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        std::fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let cols: Vec<&str> = line.split('\t').collect();
                let is_new_tab = cols.windows(2).any(|pair| pair == ["action", "new-tab"]);
                if !is_new_tab {
                    return None;
                }
                let name = cols
                    .windows(2)
                    .find_map(|pair| (pair[0] == "--name").then_some(pair[1]))?
                    .to_owned();
                let takes_focus = !cols.contains(&"--no-focus");
                Some((name, takes_focus))
            })
            .collect()
    };

    assert_eq!(
        [
            ("human", run_case("human", &[], false)),
            ("bg", run_case("bg", &["--bg"], false)),
            ("agent-caller", run_case("agent", &[], true)),
        ],
        [
            (
                "human",
                vec![
                    ("newest".to_owned(), true),
                    ("middle".to_owned(), false),
                    ("oldest".to_owned(), false),
                ],
            ),
            (
                "bg",
                vec![
                    ("newest".to_owned(), false),
                    ("middle".to_owned(), false),
                    ("oldest".to_owned(), false),
                ],
            ),
            (
                "agent-caller",
                vec![
                    ("newest".to_owned(), false),
                    ("middle".to_owned(), false),
                    ("oldest".to_owned(), false),
                ],
            ),
        ],
        "all-closed lane restore must open tabs freshest first and focus only the lead tab for human callers"
    );
}
