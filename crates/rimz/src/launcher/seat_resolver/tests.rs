use std::path::{Path, PathBuf};

use jiff::Timestamp;

use super::*;
use crate::agents::{AgentStatus, PermissionMode};
use crate::config::{MachineConfig, Profile, RoleBinding, Team};
use crate::harness::plan::{
    ClampSource, EmbeddedAdmission, LaunchFinalizeWarning, PermissionClamp, PermissionClampSource,
    check_child_permission_mode,
};
use crate::harness::run::SupervisedRunRequest;
use crate::harness::seat::{LaunchKnobs, SeatRequest};
use crate::ids::AgentKind;
use crate::{RuntimePaths, StatePaths};

fn configured_profile(
    agent: &str,
    mode: Option<PermissionMode>,
    model: Option<&str>,
    effort: Option<&str>,
    system_prompt_file: Option<PathBuf>,
) -> Profile {
    Profile {
        empty_dir: None,
        variant: None,
        definition: None,
        kind_defaults: false,
        kind_base: false,
        built_in_base: false,
        base_native_wins: Vec::new(),
        tools: None,
        auto_compact_default: None,
        model_tier: None,
        tier_stamp: None,
        agent: agent.to_owned(),
        isolation: None,
        description: None,
        subagents: None,
        model_reminder: None,
        keep_warm: None,
        headroom: None,
        idle_compact: None,
        smart_compact: None,
        mode,
        model: model.map(str::to_owned),
        inherit_model: false,
        effort: effort.map(str::to_owned),
        fast: None,
        code_mode: None,
        budget: None,
        timeout: None,
        auto_compact: None,
        system_prompt_file: system_prompt_file.map(Into::into),
        append_system_prompt_files: Vec::new(),
        skills: None,
        seat_consensus_skill: false,
        mcps: None,
        allowed_tools: None,
        env: Default::default(),
    }
}

fn role_binding(role: &str) -> RoleBinding {
    RoleBinding {
        signals: Vec::new(),
        owns: Vec::new(),
        flip_compact: None,
        idle_compact: None,
        smart_compact: None,
        keep_warm: None,
        role: role.to_owned(),
        profile: format!("{role}-profile"),
        mode: None,
        model: None,
        effort: None,
        fast: None,
        budget: None,
        auto_compact: None,
    }
}

fn effective_launch(
    machine: &MachineConfig,
    project_root: &Path,
) -> crate::config::effective::LaunchAgents {
    crate::config::effective::load_with_roots(
        machine,
        project_root,
        &project_root.join("config-home"),
    )
    .expect("effective launch config")
}

fn supervised_request(spec: &str, prompt: &str) -> SupervisedRunRequest {
    SupervisedRunRequest::new(
        SeatRequest::for_profile(spec),
        prompt.to_owned(),
        crate::agents::ManagedLaunchState::PendingResolution,
    )
}

fn provider_record(
    login: Option<crate::agents::account::RecordedLogin>,
    probed_at_ms: u64,
    ok: bool,
    login_at_ms: Option<u64>,
) -> crate::agents::account::ProviderRecord {
    crate::agents::account::ProviderRecord {
        consecutive_failures: 0,
        version_probed_at_ms: None,
        inputs_stamp: None,
        profile: None,
        probe_error: None,
        login,
        probed_at_ms,
        ok,
        account: None,
        login_at_ms,
        stamps: Default::default(),
        live_credentials: Default::default(),
    }
}

struct SupervisedPlan<'a> {
    request: &'a SupervisedRunRequest,
    caller: Option<&'a AgentState>,
    lane: Option<(LaneName, &'a str)>,
    parent_isolation: Option<Isolation>,
    machine: &'a MachineConfig,
}

impl SupervisedPlan<'_> {
    fn run(&self, root: &Path) -> (Result<ResolvedSeat>, Vec<LaunchFinalizeWarning>) {
        let workspace =
            crate::workspace::WorkspaceResolver::resolve(root, None).expect("resolve workspace");
        let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
        let cache_root = root.join(".rimz-test");
        let runtime = RuntimePaths::under(id.clone(), &cache_root).expect("runtime");
        let state = StatePaths::under(id, &cache_root).expect("state");
        let effective = effective_launch(self.machine, &workspace.project_root);
        let facts = ResolveFacts::read(
            &runtime,
            &state,
            &workspace.project_root,
            self.machine,
            Timestamp::now(),
        );
        let knobs = LaunchKnobs {
            append_system_prompt_files: self.request.append_system_prompt_files.clone(),
            passthrough: self.request.passthrough.clone(),
            ..Default::default()
        };
        let lane = self
            .lane
            .as_ref()
            .map(|(channel, team)| (channel, *team, [].as_slice()));
        match resolve_seat(
            &self.request.seat,
            SeatContext::Supervised(SupervisedSeatContext {
                prompt: &self.request.prompt,
                subagent: self.request.subagent,
                subagent_profile: self.request.subagent_profile,
                background: self.request.background,
                team_seat_alone: self.request.team_seat_alone,
                call: self.request.call.as_ref(),
                knobs: &knobs,
                caller: self.caller,
                lane,
                parent_isolation: self.parent_isolation,
                machine: self.machine,
                effective: &effective,
                embedded: EmbeddedAdmission::None,
            }),
            &facts,
        ) {
            Ok(resolved) => {
                let warnings = resolved.warnings.clone();
                (Ok(resolved), warnings)
            }
            Err(err) => (Err(err.source), err.warnings),
        }
    }
}

fn plan_one(request: &SupervisedRunRequest, machine: &MachineConfig, root: &Path) -> ResolvedSeat {
    let (planned, _warnings) = SupervisedPlan {
        request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine,
    }
    .run(root);
    planned.expect("supervised launch plan")
}

#[test]
fn a_request_account_pin_outranks_a_subagents_parent() {
    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig {
        accounts: toml::from_str(&format!(
            "[codex.spare]\nhome = {:?}\n[codex.work]\nhome = {:?}\n",
            dir.path().join("codex-spare"),
            dir.path().join("codex-work"),
        ))
        .unwrap(),
        ..Default::default()
    };
    machine
        .accounts
        .use_accounts
        .insert(AgentKind::new_unchecked("codex"), "spare".parse().unwrap());
    let mut caller = AgentState::stub("codex", "parent", AgentStatus::Running);
    caller.login = Some("spare".parse().unwrap());

    let mut request = supervised_request("codex", "fix-it");
    request.subagent = true;
    let (inherited, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    assert_eq!(inherited.unwrap().login.name().as_str(), "spare");

    request.seat.account = Some("work".parse().unwrap());
    let (pinned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    assert_eq!(pinned.unwrap().login.name().as_str(), "work");
}

#[test]
fn supervised_selection_checks_subagent_allowlist() {
    let dir = tempfile::tempdir().unwrap();
    let mut caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.profile = Some("planner".to_owned());
    let mut machine = MachineConfig::default();
    machine.agents.profiles = toml::from_str(
        r#"
        [planner]
        agent = "claude"
        subagents = ["explorer"]
        "#,
    )
    .expect("profiles");
    machine.subagents.profiles.0.insert(
        "explorer".to_owned(),
        configured_profile("claude", None, None, None, None),
    );

    let mut request = supervised_request("explorer", "fix-it");
    request.subagent = true;
    request.seat.harness = Some(crate::agents::resolve_harness("codex").unwrap());
    request.seat.model = Some("gpt-5.4".to_owned());
    let (allowed, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let allowed = allowed.expect("allowed subagent with unlisted --harness");
    assert_eq!(allowed.cell.kind.as_str(), "codex");

    request.seat.profile = Some("codex".to_owned());
    request.seat.harness = Some(crate::agents::resolve_harness("claude").unwrap());
    request.seat.model = None;
    let (refused, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let error = refused.expect_err("unlisted subagent");
    assert!(error.to_string().contains("profile `planner`"), "{error:#}");
}

#[test]
fn resolve_seat_pinned_logged_in_account_reports_yes_with_probe_time() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let cache_root = dir.path().join(".rimz-test");
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    let machine = MachineConfig {
        accounts: toml::from_str(&format!(
            "[codex.work]\nhome = {:?}\n",
            dir.path().join("codex-work"),
        ))
        .unwrap(),
        ..Default::default()
    };
    let probed_ms: u64 = 1_700_000_000_000;
    let now = Timestamp::from_millisecond(probed_ms as i64 + 5_000).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: [(
                "codex@work".parse().unwrap(),
                provider_record(
                    Some(crate::agents::account::RecordedLogin::LoggedIn),
                    probed_ms,
                    true,
                    Some(probed_ms),
                ),
            )]
            .into(),
        },
    )
    .unwrap();
    let effective = effective_launch(&machine, &workspace.project_root);
    let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
    let mut request = SeatRequest::for_profile("codex");
    request.account = Some("work".parse().unwrap());
    let knobs = LaunchKnobs::default();
    let resolved = resolve_seat(
        &request,
        SeatContext::Supervised(SupervisedSeatContext {
            prompt: "work",
            subagent: false,
            subagent_profile: false,
            background: false,
            team_seat_alone: false,
            call: None,
            knobs: &knobs,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
            effective: &effective,
            embedded: EmbeddedAdmission::None,
        }),
        &facts,
    )
    .expect("resolve pinned seat");
    assert_eq!(resolved.login.name().as_str(), "work");
    assert_eq!(
        resolved.readiness,
        SeatReadiness {
            status: SeatReadinessStatus::Yes,
            checked_at: Some(Timestamp::from_millisecond(probed_ms as i64).unwrap()),
        }
    );
}

#[test]
fn resolve_seat_non_tier_kind_logged_out_default_reports_no_without_changing_routing() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let cache_root = dir.path().join(".rimz-test");
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    let machine = MachineConfig::default();
    let probed_ms: u64 = 1_700_000_000_000;
    let now = Timestamp::from_millisecond(probed_ms as i64 + 5_000).unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: [(
                "hermes@default".parse().unwrap(),
                provider_record(
                    Some(crate::agents::account::RecordedLogin::LoggedOut),
                    probed_ms,
                    true,
                    Some(probed_ms),
                ),
            )]
            .into(),
        },
    )
    .unwrap();
    let effective = effective_launch(&machine, &workspace.project_root);
    let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
    assert_eq!(
        facts.availability.unavailable("hermes", "any-model"),
        None,
        "routing for non-tier kinds must stay unchanged"
    );
    let request = SeatRequest::for_profile("hermes");
    let knobs = LaunchKnobs::default();
    let resolved = resolve_seat(
        &request,
        SeatContext::Supervised(SupervisedSeatContext {
            prompt: "work",
            subagent: false,
            subagent_profile: false,
            background: false,
            team_seat_alone: false,
            call: None,
            knobs: &knobs,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
            effective: &effective,
            embedded: EmbeddedAdmission::None,
        }),
        &facts,
    )
    .expect("resolve non-tier kind");
    assert_eq!(
        resolved.readiness,
        SeatReadiness {
            status: SeatReadinessStatus::No(TierSkipReason::LoggedOut),
            checked_at: Some(Timestamp::from_millisecond(probed_ms as i64).unwrap()),
        }
    );
}

#[test]
fn resolve_seat_corrupt_accounts_cache_reports_unknown_with_reason() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let cache_root = dir.path().join(".rimz-test");
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    let machine = MachineConfig::default();
    let path = runtime.shared_accounts_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{not valid json").unwrap();
    let effective = effective_launch(&machine, &workspace.project_root);
    let facts = ResolveFacts::read(
        &runtime,
        &state,
        &workspace.project_root,
        &machine,
        Timestamp::now(),
    );
    let request = SeatRequest::for_profile("claude");
    let knobs = LaunchKnobs::default();
    let resolved = resolve_seat(
        &request,
        SeatContext::Supervised(SupervisedSeatContext {
            prompt: "work",
            subagent: false,
            subagent_profile: false,
            background: false,
            team_seat_alone: false,
            call: None,
            knobs: &knobs,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
            effective: &effective,
            embedded: EmbeddedAdmission::None,
        }),
        &facts,
    )
    .expect("corrupt accounts.json must not fail seat resolution");
    assert_eq!(resolved.readiness.checked_at, None);
    match resolved.readiness.status {
        SeatReadinessStatus::Unknown(AccountUnknownReason::CacheCorrupt(reason)) => {
            assert!(!reason.is_empty(), "corrupt reason must be populated");
        }
        other => panic!("expected Unknown(CacheCorrupt), got {other:?}"),
    }
}

#[test]
fn resolve_seat_ambiguous_ok_record_reports_ambiguous_login() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let cache_root = dir.path().join(".rimz-test");
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    let machine = MachineConfig::default();
    let probed_ms: u64 = 1_700_000_000_000;
    let now = Timestamp::from_millisecond(probed_ms as i64 + 5_000).unwrap();
    let mut ambiguous = provider_record(None, probed_ms, true, None);
    ambiguous.account = Some(crate::agents::AgentAccount {
        version: Some("1.0.0".to_owned()),
        ..Default::default()
    });
    assert!(ambiguous.login_is_ambiguous());
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: [("claude@default".parse().unwrap(), ambiguous)].into(),
        },
    )
    .unwrap();
    let effective = effective_launch(&machine, &workspace.project_root);
    let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
    let request = SeatRequest::for_profile("claude");
    let knobs = LaunchKnobs::default();
    let resolved = resolve_seat(
        &request,
        SeatContext::Supervised(SupervisedSeatContext {
            prompt: "work",
            subagent: false,
            subagent_profile: false,
            background: false,
            team_seat_alone: false,
            call: None,
            knobs: &knobs,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
            effective: &effective,
            embedded: EmbeddedAdmission::None,
        }),
        &facts,
    )
    .expect("ambiguous ok record must not fail seat resolution");
    assert_eq!(
        resolved.readiness,
        SeatReadiness {
            status: SeatReadinessStatus::Unknown(AccountUnknownReason::AmbiguousLogin),
            checked_at: Some(Timestamp::from_millisecond(probed_ms as i64).unwrap()),
        }
    );
}

#[test]
fn broken_named_account_still_keeps_default_availability_for_replay_and_resolver() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let cache_root = dir.path().join(".rimz-test");
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    runtime.ensure_dirs().unwrap();
    state.ensure_dirs().unwrap();

    let mut machine = MachineConfig {
        accounts: toml::from_str("[claude.broken]\nhome = \"relative/path\"\n").unwrap(),
        ..Default::default()
    };
    machine.accounts.use_accounts.insert(
        AgentKind::new_unchecked("claude"),
        "broken".parse().unwrap(),
    );

    let probed_ms: u64 = 1_700_000_000_000;
    let checked_at = Timestamp::from_millisecond(probed_ms as i64).unwrap();
    let now = Timestamp::from_millisecond(probed_ms as i64 + 5_000).unwrap();
    let claude_default = LoginKey::default_for(AgentKind::new_unchecked("claude"));
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: [(
                claude_default.clone(),
                provider_record(
                    Some(crate::agents::account::RecordedLogin::LoggedOut),
                    probed_ms,
                    true,
                    Some(probed_ms),
                ),
            )]
            .into(),
        },
    )
    .unwrap();

    let replay_availability =
        LaunchAvailability::read_for(&runtime, &state, &machine, now, [claude_default]);
    assert_eq!(
        replay_availability.unavailable_for("claude", Some(&LoginName::default_login()), "opus"),
        Some(TierSkipReason::LoggedOut)
    );
    let replay_selection = crate::config::Selection::new(&machine.tiers)
        .availability_by_login(move |kind, login, model| {
            replay_availability.unavailable_for(kind, login, model)
        })
        .for_login("claude", Some(&LoginName::default_login()))
        .tier(Some(crate::config::tiers::ModelTier::Senior));
    let mut worker = configured_profile("claude", None, None, None, None);
    worker.model_tier = Some(crate::config::tiers::TierProvenance {
        tier: crate::config::tiers::ModelTier::Senior,
        fell_back: false,
    });
    let mut replay_profiles = crate::config::ProfilesConfig::default();
    replay_profiles
        .0
        .insert("worker".to_owned(), worker.clone());
    let routed = crate::harness::spec::resolve_spec_with_selection(
        Some("worker"),
        &replay_profiles,
        &replay_profiles,
        &crate::config::CommandsConfig::default(),
        &crate::config::TeamsConfig::default(),
        replay_selection,
    )
    .expect("replay seat on logged-out claude@default routes to fallback");
    assert_eq!(routed.agent_cells().next().unwrap().kind.as_str(), "codex");

    let effective = effective_launch(&machine, &workspace.project_root);
    let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
    let mut pinned = SeatRequest::for_profile("claude");
    pinned.account = Some(LoginName::default_login());
    let knobs = LaunchKnobs::default();
    let resolved = resolve_seat(
        &pinned,
        SeatContext::Supervised(SupervisedSeatContext {
            prompt: "work",
            subagent: false,
            subagent_profile: false,
            background: false,
            team_seat_alone: false,
            call: None,
            knobs: &knobs,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
            effective: &effective,
            embedded: EmbeddedAdmission::None,
        }),
        &facts,
    )
    .expect("resolve pinned claude@default despite broken named account");
    assert_eq!(
        resolved.readiness,
        SeatReadiness {
            status: SeatReadinessStatus::No(TierSkipReason::LoggedOut),
            checked_at: Some(checked_at),
        }
    );

    let caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    let mut subagent_machine = machine.clone();
    subagent_machine
        .subagents
        .profiles
        .0
        .insert("worker".to_owned(), worker);
    let subagent_effective = effective_launch(&subagent_machine, &workspace.project_root);
    let mut child_request = SeatRequest::for_profile("worker");
    child_request.model = Some("senior".to_owned());
    let child = resolve_seat(
        &child_request,
        SeatContext::Supervised(SupervisedSeatContext {
            prompt: "work",
            subagent: true,
            subagent_profile: false,
            background: true,
            team_seat_alone: false,
            call: None,
            knobs: &knobs,
            caller: Some(&caller),
            lane: None,
            parent_isolation: None,
            machine: &subagent_machine,
            effective: &subagent_effective,
            embedded: EmbeddedAdmission::None,
        }),
        &facts,
    )
    .expect("subagent with claude@default parent routes away from logged-out default");
    assert_eq!(child.cell.kind.as_str(), "codex");
}

#[test]
fn resolve_layout_pass_stops_at_first_seat_refusal_including_unsupported_max_turns() {
    let dir = tempfile::tempdir().unwrap();
    let base_prompt = dir.path().join("base.md");
    let append_prompt = dir.path().join("append.md");
    std::fs::write(&base_prompt, "base").unwrap();
    std::fs::write(&append_prompt, "append").unwrap();

    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let cache_root = dir.path().join(".rimz-test");
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "codex-base".to_owned(),
        configured_profile("codex", None, None, None, Some(base_prompt)),
    );
    let effective = effective_launch(&machine, &workspace.project_root);
    let facts = ResolveFacts::read(
        &runtime,
        &state,
        &workspace.project_root,
        &machine,
        Timestamp::now(),
    );

    let seat = SeatRequest {
        profile: Some("codex-base,claude".to_owned()),
        mode: Some(PermissionMode::AutoApprove),
        max_turns: Some(3),
        ..Default::default()
    };
    let knobs = LaunchKnobs {
        append_system_prompt_files: vec![append_prompt],
        ..Default::default()
    };
    let err = resolve_layout_pass(
        &LayoutPassRequest {
            seat: &seat,
            knobs: &knobs,
            scope: ProfileScope::Agents,
            prompt: None,
            budget: None,
            lane: None,
            enforce_name_cardinality: false,
            embedded: EmbeddedAdmission::None,
            teams_scene: false,
            one_seat: false,
            single_agent_only: false,
            call: None,
            leader_default_mode: None,
            disallow_team: false,
            cohort_probe: None,
        },
        None,
        &machine,
        &effective,
        &facts,
    )
    .err()
    .expect("cell 0 unsupported max-turns must stop layout pass immediately");
    assert!(
        matches!(
            err.source
                .downcast_ref::<crate::harness::plan::LaunchFinalizeError>(),
            Some(
                crate::harness::plan::LaunchFinalizeError::UnsupportedMaxTurns {
                    agent: "codex",
                    ..
                }
            )
        ),
        "expected cell 0 UnsupportedMaxTurns ahead of cell 1 finalize error, got: {:#}",
        err.source
    );
    assert!(
        err.warnings
            .iter()
            .any(|warning| warning.to_string().contains("codex")),
        "cell 0 warnings must be carried: {:?}",
        err.warnings
    );

    let two_unsupported = SeatRequest {
        profile: Some("codex,pi".to_owned()),
        mode: Some(PermissionMode::AutoApprove),
        max_turns: Some(3),
        ..Default::default()
    };
    let empty_knobs = LaunchKnobs::default();
    let max_turns_err = resolve_layout_pass(
        &LayoutPassRequest {
            seat: &two_unsupported,
            knobs: &empty_knobs,
            scope: ProfileScope::Agents,
            prompt: None,
            budget: None,
            lane: None,
            enforce_name_cardinality: false,
            embedded: EmbeddedAdmission::None,
            teams_scene: false,
            one_seat: false,
            single_agent_only: false,
            call: None,
            leader_default_mode: None,
            disallow_team: false,
            cohort_probe: None,
        },
        None,
        &machine,
        &effective,
        &facts,
    )
    .err()
    .expect("cell 0 unsupported max-turns must stop before cell 1");
    assert!(
        matches!(
            max_turns_err
                .source
                .downcast_ref::<crate::harness::plan::LaunchFinalizeError>(),
            Some(
                crate::harness::plan::LaunchFinalizeError::UnsupportedMaxTurns {
                    agent: "codex",
                    ..
                }
            )
        ),
        "expected first UnsupportedMaxTurns (codex), got: {:#}",
        max_turns_err.source
    );
    let rendered: Vec<String> = max_turns_err
        .warnings
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        rendered.iter().any(|line| line.contains("codex"))
            && !rendered.iter().any(|line| line.contains("pi")),
        "only seat 0 warnings must be collected when seat 0 refuses: {rendered:?}"
    );
}

#[test]
fn resolve_seat_writes_nothing_and_starts_nothing() {
    crate::testkit::read_only::run_in_sandbox(
        "RIMZ_TEST_RESOLVE_SEAT_READ_ONLY",
        "launcher::seat_resolver::tests::resolve_seat_writes_nothing_and_starts_nothing",
        |env| {
            let sentinel = env.sentinel;
            let home = env.home;
            let rimz_home = env.rimz_home;
            let xdg_state = env.xdg_state;
            let xdg_cache = env.xdg_cache;
            let xdg_runtime = env.xdg_runtime;
            let project_root = home.join("repo");
            std::fs::create_dir_all(&project_root).unwrap();
            let project_root = std::fs::canonicalize(&project_root).unwrap();
            for dir in ["agents", "subagents", "teams"] {
                std::fs::create_dir_all(rimz_home.join(dir)).unwrap();
            }
            for (rel, content) in [
                (
                    "agents/claude.md",
                    "---\ndescription: Claude base\n---\nBase.",
                ),
                (
                    "agents/codex.md",
                    "---\ndescription: Codex base\n---\nBase.",
                ),
                (
                    "agents/worker.md",
                    "---\ndescription: Worker\ntier: junior\ntools: [Read]\n---\nCraft.",
                ),
                (
                    "agents/reviewer.md",
                    "---\ndescription: Reviewer\nharness: codex\ntools: [Read]\n---\nReview.",
                ),
                (
                    "subagents/helper.md",
                    "---\ndescription: Helper\nharness: claude\nisolation: host\ntools: [Read]\n---\nHelp.",
                ),
                (
                    "teams/pair.md",
                    "---\ndescription: Pair\nleader: lead\nstages: [Work]\nroles:\n  - profile: worker\n    role: lead\n    owns: [Work]\n  - profile: reviewer\n    role: reviewer\n---\nTeam.",
                ),
            ] {
                std::fs::write(rimz_home.join(rel), content).unwrap();
            }
            let config_toml = format!(
                "[tiers]\njunior = [\"sonnet\", \"sol\"]\n[accounts.claude.rimio]\nhome = {:?}\n[accounts.codex.rimio]\nhome = {:?}\n[accounts.use]\nclaude = \"rimio\"\ncodex = \"rimio\"\n",
                home.join("claude-rimio"),
                home.join("codex-rimio"),
            );
            let config_path = rimz_home.join("config.toml");
            std::fs::write(&config_path, &config_toml).unwrap();

            let machine =
                MachineConfig::parse_text(&config_path, &config_toml, &rimz_home).unwrap();
            let runtime = RuntimePaths::for_project_root(&project_root).unwrap();
            let state = StatePaths::for_project_root(&project_root).unwrap();
            let effective =
                crate::config::effective::load_with_roots(&machine, &project_root, &rimz_home)
                    .unwrap();

            let probed_ms: u64 = 1_700_000_000_000;
            let now = Timestamp::from_millisecond(probed_ms as i64 + 10_000).unwrap();
            let claude_rimio: LoginKey = "claude@rimio".parse().unwrap();
            let codex_rimio: LoginKey = "codex@rimio".parse().unwrap();
            crate::disk::atomic::write_temp_then_rename_cache(
                &runtime.shared_accounts_path(),
                &crate::agents::account::AccountsCache {
                    logins: [
                        (
                            claude_rimio.clone(),
                            provider_record(
                                Some(crate::agents::account::RecordedLogin::LoggedOut),
                                probed_ms,
                                true,
                                Some(probed_ms),
                            ),
                        ),
                        (
                            codex_rimio.clone(),
                            provider_record(
                                Some(crate::agents::account::RecordedLogin::LoggedIn),
                                probed_ms,
                                true,
                                Some(probed_ms),
                            ),
                        ),
                    ]
                    .into(),
                },
            )
            .unwrap();
            crate::disk::atomic::write_temp_then_rename_cache(
                &crate::agents::account::RateLimitsCache::shared_path(&runtime),
                &crate::agents::account::RateLimitsCache {
                    entries: [(
                        codex_rimio.clone().into(),
                        crate::agents::account::RateLimitCacheEntry::default(),
                    )]
                    .into(),
                    ..Default::default()
                },
            )
            .unwrap();
            crate::disk::atomic::write_temp_then_rename_cache(
                &runtime.shared_credits_path(),
                &crate::agents::credits::CreditsCache {
                    logins: [(
                        codex_rimio,
                        crate::agents::credits::ProviderCreditsEntry {
                            ok: true,
                            observed_at_ms: probed_ms,
                            ..Default::default()
                        },
                    )]
                    .into(),
                    ..Default::default()
                },
            )
            .unwrap();
            crate::agents::spending::write_provider_spending_cache(
                &runtime.shared_provider_spending_path(),
                &Default::default(),
            );

            let roots = [
                home.as_path(),
                xdg_state.as_path(),
                xdg_cache.as_path(),
                xdg_runtime.as_path(),
                state.root.as_path(),
                runtime.root.as_path(),
            ];

            let caller = AgentState::stub("claude", "parent", AgentStatus::Running);
            let knobs = LaunchKnobs::default();
            let run_cases = |facts: &ResolveFacts| {
                let team_seat = SeatRequest::for_profile("pair");
                let team_pass = LayoutPassRequest {
                    seat: &team_seat,
                    knobs: &knobs,
                    scope: ProfileScope::Agents,
                    prompt: None,
                    budget: None,
                    lane: None,
                    enforce_name_cardinality: false,
                    embedded: EmbeddedAdmission::None,
                    teams_scene: false,
                    one_seat: false,
                    single_agent_only: false,
                    call: None,
                    leader_default_mode: None,
                    disallow_team: false,
                    cohort_probe: None,
                };
                let team_first = resolve_layout_pass(&team_pass, None, &machine, &effective, facts)
                    .expect("team pass 1");
                let team_second =
                    resolve_layout_pass(&team_pass, None, &machine, &effective, facts)
                        .expect("team pass 2");
                assert_eq!(team_first.seats, team_second.seats);
                assert_eq!(team_first.warnings, team_second.warnings);

                let mut pinned_req = SeatRequest::for_profile("worker");
                pinned_req.account = Some("rimio".parse().unwrap());
                let pinned_ctx = || {
                    SeatContext::Supervised(SupervisedSeatContext {
                        prompt: "work",
                        subagent: false,
                        subagent_profile: false,
                        background: false,
                        team_seat_alone: false,
                        call: None,
                        knobs: &knobs,
                        caller: None,
                        lane: None,
                        parent_isolation: None,
                        machine: &machine,
                        effective: &effective,
                        embedded: EmbeddedAdmission::None,
                    })
                };
                let pinned_first =
                    resolve_seat(&pinned_req, pinned_ctx(), facts).expect("pinned 1");
                let pinned_second =
                    resolve_seat(&pinned_req, pinned_ctx(), facts).expect("pinned 2");
                assert_eq!(pinned_first, pinned_second);
                assert_eq!(pinned_first.cell.kind.as_str(), "claude");
                assert_eq!(pinned_first.login.name().as_str(), "rimio");

                let fallback_req = SeatRequest::for_profile("worker");
                let fallback_first =
                    resolve_seat(&fallback_req, pinned_ctx(), facts).expect("fallback 1");
                let fallback_second =
                    resolve_seat(&fallback_req, pinned_ctx(), facts).expect("fallback 2");
                assert_eq!(fallback_first, fallback_second);

                let sub_req = SeatRequest::for_profile("helper");
                let sub_ctx = || {
                    SeatContext::Supervised(SupervisedSeatContext {
                        prompt: "help",
                        subagent: true,
                        subagent_profile: false,
                        background: false,
                        team_seat_alone: false,
                        call: None,
                        knobs: &knobs,
                        caller: Some(&caller),
                        lane: None,
                        parent_isolation: Some(Isolation::Sandbox),
                        machine: &machine,
                        effective: &effective,
                        embedded: EmbeddedAdmission::None,
                    })
                };
                let sub_first = resolve_seat(&sub_req, sub_ctx(), facts).expect("subagent 1");
                let sub_second = resolve_seat(&sub_req, sub_ctx(), facts).expect("subagent 2");
                assert_eq!(sub_first, sub_second);
                assert_eq!(sub_first.isolation, Isolation::Sandbox);
                assert!(sub_first.isolation_clamp.is_some());

                (team_first, pinned_first, fallback_first, sub_first)
            };

            let before_valid = crate::testkit::read_only::snapshot_tree(&roots);
            let valid_facts = ResolveFacts::read(&runtime, &state, &project_root, &machine, now);
            let (team_valid, pinned_valid, fallback_valid, _sub_valid) = run_cases(&valid_facts);
            assert_eq!(team_valid.seats.len(), 2);
            assert_eq!(team_valid.seats[0].cell.kind.as_str(), "codex");
            assert_eq!(
                team_valid.seats[0].cell.launch.model.as_deref(),
                Some("sol")
            );
            assert_eq!(
                pinned_valid.readiness.status,
                SeatReadinessStatus::No(TierSkipReason::LoggedOut)
            );
            assert_eq!(fallback_valid.cell.kind.as_str(), "codex");
            assert_eq!(fallback_valid.cell.launch.model.as_deref(), Some("sol"));
            assert_eq!(fallback_valid.readiness.status, SeatReadinessStatus::Yes);
            let after_valid = crate::testkit::read_only::snapshot_tree(&roots);
            assert_eq!(before_valid, after_valid, "valid pass must write nothing");
            assert!(!sentinel.exists(), "valid pass must start nothing");

            let accounts_path = runtime.shared_accounts_path();
            let corrupt_tmp = accounts_path.with_extension("corrupt.tmp");
            std::fs::write(&corrupt_tmp, b"{corrupt json").unwrap();
            std::fs::rename(&corrupt_tmp, &accounts_path).unwrap();

            let before_corrupt = crate::testkit::read_only::snapshot_tree(&roots);
            let corrupt_facts = ResolveFacts::read(&runtime, &state, &project_root, &machine, now);
            let (_team_corrupt, pinned_corrupt, fallback_corrupt, _sub_corrupt) =
                run_cases(&corrupt_facts);
            assert!(matches!(
                pinned_corrupt.readiness.status,
                SeatReadinessStatus::Unknown(AccountUnknownReason::CacheCorrupt(_))
            ));
            assert_eq!(fallback_corrupt.cell.kind.as_str(), "claude");
            assert!(matches!(
                fallback_corrupt.readiness.status,
                SeatReadinessStatus::Unknown(AccountUnknownReason::CacheCorrupt(_))
            ));
            let after_corrupt = crate::testkit::read_only::snapshot_tree(&roots);
            assert_eq!(
                before_corrupt, after_corrupt,
                "corrupt pass must write nothing"
            );
            assert!(!sentinel.exists(), "corrupt pass must start nothing");
        },
    );
}

#[test]
fn subagent_profile_print_plan_resolves_the_subagent_table_as_a_top_level_agent() {
    let root = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "both".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    machine.subagents.profiles.0.insert(
        "both".to_owned(),
        configured_profile(
            "codex",
            Some(PermissionMode::Yolo),
            Some("gpt-5"),
            None,
            None,
        ),
    );
    let mut request = supervised_request("both", "check");
    let plain = plan_one(&request, &machine, root.path());
    assert_eq!(plain.cell.kind.as_str(), "claude");
    assert_eq!(plain.cell.launch.profile_scope, None);

    request.subagent_profile = true;
    let parent = crate::testkit::agent_state("claude", "parent", Timestamp::UNIX_EPOCH);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&parent),
        lane: None,
        parent_isolation: Some(Isolation::Host),
        machine: &machine,
    }
    .run(root.path());
    let planned = planned.expect("flagged plan");
    assert_eq!(planned.cell.kind.as_str(), "codex");
    assert_eq!(planned.cell.launch.model.as_deref(), Some("gpt-5"));
    assert_eq!(
        planned.cell.launch.profile_scope,
        Some(ProfileScope::Subagents)
    );
    assert_eq!(planned.cell.launch.mode, Some(PermissionMode::Yolo));
    assert!(planned.permission_clamp.is_none());
    assert!(planned.isolation_clamp.is_none());
    assert!(!planned.yolo_sandbox);

    request.seat.profile = Some("codex".to_owned());
    let (refused, _) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(root.path());
    assert_eq!(
        refused.map(|_| ()).map_err(|err| err.to_string()),
        Err("--subagent-profile takes one profile name defined in subagents/, and `codex` is an agent kind".to_owned())
    );
}

#[test]
fn mini_overrides_keep_the_tier_model_and_record_the_runtime() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::write(
        root.path().join("agents/opencode.md"),
        "---\ndescription: Base\n---\nBase.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/worker.md"),
        "---\ndescription: Worker\nharness: opencode\nmodel: deepseek-v4.1-flash\n---\nCraft.",
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    let actual = [false, true].map(|tier| {
        let mut request = supervised_request("worker", "Read the brief.");
        request.seat.harness = Some(crate::agents::resolve_harness("opencode-mini").unwrap());
        if tier {
            request.seat.model = Some(crate::config::tiers::ModelTier::Junior.to_string());
        } else {
            request.seat.model = Some("deepseek-v4.1-flash".into());
        }
        let (launch, _) = SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(root.path());
        launch
            .map(|launch| {
                let record = launch.cell.launch.record.as_ref().unwrap();
                (
                    launch.cell.kind.to_string(),
                    launch.cell.args.first().map(String::as_str) == Some("mini"),
                    launch.cell.launch.model.clone(),
                    record.harness.clone(),
                    record.agent.clone(),
                    launch.cell.launch.tier.is_some(),
                )
            })
            .map_err(|error| error.to_string())
    });
    assert_eq!(
        actual,
        [
            Ok((
                "opencode".into(),
                true,
                Some("deepseek-v4.1-flash".into()),
                Some("opencode-mini".into()),
                None,
                false
            )),
            Ok((
                "opencode".into(),
                true,
                Some("sol".into()),
                Some("opencode-mini".into()),
                None,
                true
            )),
        ]
    );
}

#[test]
fn tier_override_changes_the_supervised_launch_runtime_unless_pinned() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for kind in ["claude", "codex"] {
        std::fs::write(
            root.path().join(format!("agents/{kind}.md")),
            "---\ndescription: Base\n---\nBase.",
        )
        .unwrap();
    }
    std::fs::write(
        root.path().join("agents/worker.md"),
        "---\ndescription: Worker\nharness: codex\ntier: senior\ntools: [Bash]\n---\nCraft.",
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    let mut request = supervised_request("worker", "Read the brief.");
    request.seat.model = Some(crate::config::tiers::ModelTier::Principal.to_string());
    let launch = plan_one(&request, &machine, root.path());
    assert_eq!(launch.cell.kind.as_str(), "claude");
    assert_eq!(launch.cell.launch.model.as_deref(), Some("fable"));
    assert!(launch.cell.args.iter().any(|arg| arg == "--tools"));

    request.seat.harness = Some(crate::agents::resolve_harness("codex").unwrap());
    let (refused, _) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(root.path());
    let err = refused
        .expect_err("pinned codex must not fall back to claude on principal")
        .to_string();
    assert!(err.contains("codex"), "{err}");
}

#[test]
fn definition_timeout_survives_harness_tier_and_model_overrides() {
    let root = tempfile::tempdir().unwrap();
    for dir in ["agents", "subagents"] {
        std::fs::create_dir(root.path().join(dir)).unwrap();
    }
    for kind in ["claude", "codex"] {
        std::fs::write(
            root.path().join(format!("agents/{kind}.md")),
            "---\ndescription: Base\n---\nBase.",
        )
        .unwrap();
    }
    std::fs::write(
        root.path().join("subagents/worker.md"),
        "---\ndescription: Worker\nharness: codex\ntier: senior\ntools: [Bash]\ntimeout: 90m\n---\nCraft.",
    )
    .unwrap();
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.subagents.profiles = definitions.subagent_profiles;
    let overrides: [fn(&mut SupervisedRunRequest); 4] = [
        |_| {},
        |request| {
            request.seat.harness = Some(crate::agents::resolve_harness("claude").unwrap());
            request.seat.model = Some("sonnet".into());
        },
        |request| request.seat.model = Some(crate::config::tiers::ModelTier::Principal.to_string()),
        |request| request.seat.model = Some("sol".into()),
    ];
    let timeouts = overrides.map(|apply| {
        let mut request = supervised_request("worker", "Read the brief.");
        request.subagent = true;
        apply(&mut request);
        plan_one(&request, &machine, root.path()).cell.timeout
    });
    assert_eq!(timeouts, [Some(std::time::Duration::from_secs(90 * 60)); 4]);
}

#[test]
fn supervised_account_pin_keeps_the_provider_while_unpinned_falls_back() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let runtime = RuntimePaths::under(id, &root.path().join(".rimz-test")).unwrap();
    let mut machine = MachineConfig {
        accounts: toml::from_str(&format!(
            "[claude.rimio]\nhome = {:?}\n[codex.rimio]\nhome = {:?}\n",
            root.path().join("claude-rimio"),
            root.path().join("codex-rimio"),
        ))
        .unwrap(),
        ..Default::default()
    };
    machine
        .accounts
        .use_accounts
        .insert(AgentKind::new_unchecked("claude"), "rimio".parse().unwrap());
    machine
        .accounts
        .use_accounts
        .insert(AgentKind::new_unchecked("codex"), "rimio".parse().unwrap());
    std::fs::create_dir(root.path().join("agents")).unwrap();
    for (name, fields) in [
        ("claude", ""),
        ("codex", ""),
        ("sonnet", "harness: claude\ntier: junior\ntools: [Read]\n"),
    ] {
        std::fs::write(
            root.path().join(format!("agents/{name}.md")),
            format!("---\ndescription: Probe\n{fields}---\nCraft."),
        )
        .unwrap();
    }
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: [(
                "claude@rimio".parse().unwrap(),
                provider_record(
                    Some(crate::agents::account::RecordedLogin::LoggedOut),
                    1,
                    true,
                    None,
                ),
            )]
            .into(),
        },
    )
    .unwrap();

    for loop_task in [None, Some("ping")] {
        for (account, expected_kind, expected_model) in [
            (None, "codex", "sol"),
            (Some("rimio".parse().unwrap()), "claude", "sonnet"),
        ] {
            let mut request = supervised_request("sonnet", "ping");
            request.loop_task = loop_task.map(str::to_owned);
            request.seat.account = account;
            let (launch, _) = SupervisedPlan {
                request: &request,
                caller: None,
                lane: None,
                parent_isolation: None,
                machine: &machine,
            }
            .run(root.path());
            let launch = launch.unwrap();
            assert_eq!(
                launch.cell.kind.as_str(),
                expected_kind,
                "{:?}, loop {loop_task:?}",
                request.seat.account
            );
            assert_eq!(launch.cell.launch.model.as_deref(), Some(expected_model));
            assert_eq!(
                launch
                    .cell
                    .launch
                    .tier
                    .as_ref()
                    .map(|stamp| (stamp.tier, stamp.model.as_str())),
                Some((crate::config::tiers::ModelTier::Junior, expected_model)),
                "{:?}, loop {loop_task:?}",
                request.seat.account
            );
        }
    }
}

#[test]
fn supervised_launch_normalizes_model_and_effort_overrides() {
    let mut request = supervised_request("codex", "fix-it");
    request.seat.model = Some(" gpt-5 ".to_owned());
    request.seat.effort = Some(" low ".to_owned());
    let dir = tempfile::tempdir().expect("temp dir");
    let launch = plan_one(&request, &MachineConfig::default(), dir.path());
    assert_eq!(launch.cell.launch.model.as_deref(), Some("gpt-5"));
    assert_eq!(launch.cell.launch.effort.as_deref(), Some("low"));
}

#[test]
fn supervised_launch_refuses_a_prompt_that_looks_like_a_spec() {
    let mut request = supervised_request("claude", "amp");
    request.subagent = true;
    let dir = tempfile::tempdir().expect("temp dir");
    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &MachineConfig::default(),
    }
    .run(dir.path());
    let err = planned.expect_err("spec-like prompt");
    assert!(
        err.to_string()
            .contains("prompt `amp` looks like another spec cell"),
        "{err:#}"
    );
}

#[test]
fn supervised_launch_qualifies_a_bare_role_in_its_team_lane() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "claude-agent".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    machine.agents.teams.0.insert(
        "forge".to_owned(),
        Team {
            keep_warm: None,
            roles: vec![RoleBinding {
                profile: "claude-agent".to_owned(),
                ..role_binding("reviewer")
            }],
            leader: Some("reviewer".to_owned()),
            layout: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    );
    let request = supervised_request("reviewer", "Review the diff.");
    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: Some(("forge".parse().unwrap(), "forge")),
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("lane role launch");
    assert_eq!(
        launch.inferred_lane.as_ref().map(|lane| lane.as_str()),
        Some("forge")
    );
    assert_eq!(launch.team_name.as_deref(), Some("forge"));
    assert_eq!(launch.cell.launch.role.as_deref(), Some("reviewer"));

    let request = supervised_request("claude", "Review the diff.");
    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: Some(("forge".parse().unwrap(), "forge")),
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    assert_eq!(planned.expect("kind launch").inferred_lane, None);

    machine.subagents.profiles.0.insert(
        "reviewer".to_owned(),
        configured_profile("codex", None, Some("gpt-5"), None, None),
    );
    let plan = |machine: &MachineConfig, subagent_profile: bool| {
        let mut request = supervised_request("reviewer", "Review the diff.");
        request.subagent_profile = subagent_profile;
        request.subagent = !subagent_profile;
        SupervisedPlan {
            request: &request,
            caller: None,
            lane: Some(("forge".parse().unwrap(), "forge")),
            parent_isolation: None,
            machine,
        }
        .run(dir.path())
        .0
    };
    assert!(matches!(
        plan(&machine, false)
            .expect_err("a child's bare name is ambiguous in the lane")
            .downcast_ref::<crate::harness::spec::LayoutErr>(),
        Some(crate::harness::spec::LayoutErr::AmbiguousInChannel { .. })
    ));
    let mut same_name = machine.clone();
    same_name.agents.profiles.0.insert(
        "reviewer".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    same_name.agents.teams.0.get_mut("forge").unwrap().roles[0].profile = "reviewer".to_owned();
    for machine in [&machine, &same_name] {
        let launch = plan(machine, true).expect("flagged launch in the lane");
        assert_eq!(launch.inferred_lane, None);
        assert_eq!(launch.team_name, None);
        assert_eq!(launch.cell.kind.as_str(), "codex");
        assert_eq!(launch.cell.launch.role, None);
        assert_eq!(
            launch.cell.launch.profile_scope,
            Some(ProfileScope::Subagents)
        );
    }
}

#[test]
fn supervised_launch_refuses_layouts_beyond_one_agent_cell() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine
        .agents
        .commands
        .0
        .insert("logs".to_owned(), "tail -f run.log".to_owned());
    for (spec, refusal) in [
        (
            "claude,codex",
            "--print requires a layout with exactly one agent cell",
        ),
        ("claude,logs", "--print requires a single-cell agent layout"),
    ] {
        let request = supervised_request(spec, "work");
        let (planned, _warnings) = SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let err = planned.expect_err(spec);
        assert_eq!(err.to_string(), refusal);
    }
}

#[test]
fn a_fire_stamped_print_run_of_more_than_one_agent_meets_the_ordinary_refusal() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "claude-agent".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    let team = |roles: &[&str]| Team {
        keep_warm: None,
        roles: roles
            .iter()
            .map(|role| RoleBinding {
                profile: "claude-agent".to_owned(),
                ..role_binding(role)
            })
            .collect(),
        leader: roles.first().map(|role| (*role).to_owned()),
        layout: None,
        consensus: Vec::new(),
        append_system_prompt_files: Vec::new(),
        stages: Vec::new(),
    };
    machine
        .agents
        .teams
        .0
        .insert("pair".to_owned(), team(&["coder", "reviewer"]));
    machine
        .agents
        .teams
        .0
        .insert("solo".to_owned(), team(&["coder"]));
    let plan = |spec: &str| {
        let mut request = supervised_request(spec, "work");
        request.loop_task = Some("nightly".to_owned());
        request.loop_fire = Some(crate::ids::FireId::new(&crate::ids::TaskId::new()));
        SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path())
        .0
    };
    for spec in ["pair", "claude,codex"] {
        let err = plan(spec).expect_err(spec);
        assert_eq!(
            err.to_string(),
            "--print requires a layout with exactly one agent cell"
        );
    }
    let solo = plan("solo").expect("a one-role team runs as a -p run under a fire");
    assert_eq!(solo.team_name.as_deref(), Some("solo"));
}

#[test]
fn an_agent_calls_run_refuses_a_command_or_a_team_seat_in_the_tools_terms() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine
        .agents
        .commands
        .0
        .insert("logs".to_owned(), "tail -f run.log".to_owned());
    machine.agents.profiles.0.insert(
        "claude-agent".to_owned(),
        configured_profile("claude", None, Some("opus"), None, None),
    );
    machine.agents.teams.0.insert(
        "pair".to_owned(),
        Team {
            keep_warm: None,
            roles: ["coder", "reviewer"]
                .iter()
                .map(|role| RoleBinding {
                    profile: "claude-agent".to_owned(),
                    ..role_binding(role)
                })
                .collect(),
            leader: Some("coder".to_owned()),
            layout: None,
            consensus: Vec::new(),
            append_system_prompt_files: Vec::new(),
            stages: Vec::new(),
        },
    );
    for (spec, refusal) in [
        ("logs", "`logs` runs no agent; `agent` launches one"),
        ("pair", "`pair` is a team; launch it with `team`"),
        (
            "pair.reviewer",
            "`pair.reviewer` is a seat of team `pair`; with `stay: false` `agent` runs one agent \
             outside any team, so launch it with `stay: true` or launch the team with `team`",
        ),
    ] {
        let mut request = supervised_request(spec, "work");
        request.background = true;
        request.call = Some(CallSpec {
            stay: crate::harness::block::Stay::TurnEnd,
            schema: None,
            timeout: None,
        });
        let (planned, _warnings) = SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        assert_eq!(planned.expect_err(spec).to_string(), refusal);
    }
    let mut request = supervised_request("pair.reviewer", "work");
    request.background = true;
    request.team_seat_alone = true;
    request.call = Some(CallSpec {
        stay: crate::harness::block::Stay::TurnEnd,
        schema: None,
        timeout: Some(std::time::Duration::from_secs(60)),
    });
    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let planned = planned.expect("the CLI runs a team seat alone");
    assert_eq!(planned.team_name.as_deref(), Some("pair"));
}

#[test]
fn supervised_subagent_is_capped_at_its_sandboxed_parent() {
    use Isolation::{Host, Sandbox, Scoped};
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.subagents.profiles.0.insert(
        "worker".to_owned(),
        Profile {
            isolation: Some(Host),
            ..configured_profile("claude", None, None, None, None)
        },
    );
    let mut request = supervised_request("worker", "work");
    request.subagent = true;
    let caller = AgentState::stub("claude", "parent", AgentStatus::Running);

    let (planned, _warnings) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(Sandbox),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("sandbox-capped subagent");
    assert_eq!(
        launch.isolation_clamp,
        Some(ClampSource::ProfileDefault {
            requested: Host,
            parent: Sandbox
        })
    );
    assert_eq!(launch.cell.launch.isolation, Some(Sandbox));

    let mut explicit = request.clone();
    explicit.seat.isolation = Some(Host);
    let (refused, _) = SupervisedPlan {
        request: &explicit,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(Sandbox),
        machine: &machine,
    }
    .run(dir.path());
    let err = refused
        .expect_err("sandbox parent refuses explicit host child")
        .to_string();
    assert!(
        err.contains("sandbox parent") && err.contains("--isolation host"),
        "{err}"
    );

    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(Scoped),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("scoped parent allows host-default subagent");
    assert_eq!(launch.isolation_clamp, None);
    assert_eq!(launch.cell.launch.isolation, None);

    let (planned, _) = SupervisedPlan {
        request: &explicit,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(Scoped),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("scoped parent allows explicit host subagent");
    assert_eq!(launch.isolation_clamp, None);
    assert_eq!(launch.cell.launch.isolation, Some(Host));

    let mut recorded_scoped_caller = caller;
    recorded_scoped_caller.isolation = Some(Scoped);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&recorded_scoped_caller),
        lane: None,
        parent_isolation: Some(Scoped),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("recorded override still inherits");
    assert_eq!(launch.isolation_clamp, None);
    assert_eq!(launch.cell.launch.isolation, Some(Scoped));
}

#[test]
fn sandbox_parent_caps_a_no_switch_child_without_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let machine = MachineConfig::default();
    let mut request = supervised_request("pi", "work");
    request.subagent = true;
    let caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: Some(Isolation::Sandbox),
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.expect("sandbox child plan");
    assert_eq!(
        launch.isolation_clamp,
        Some(ClampSource::MachinePolicy {
            requested: Isolation::Host,
            parent: Isolation::Sandbox,
        })
    );
    assert_eq!(launch.cell.kind.as_str(), "pi");
    assert_eq!(launch.cell.launch.isolation, Some(Isolation::Sandbox));
}

#[test]
fn supervised_permission_cap_renders_and_records_only_the_parent_grant() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = supervised_request("codex", "work");
    request.subagent = true;
    let mut caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.mode = Some(PermissionMode::Ask);
    let machine = MachineConfig::default();
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(launch.cell.launch.mode, Some(PermissionMode::Ask));
    assert_eq!(
        launch.cell.args,
        crate::agents::find_definition("codex")
            .unwrap()
            .spec()
            .launch
            .permission_args(PermissionMode::Ask)
    );
    assert_eq!(
        launch.permission_clamp,
        Some(PermissionClamp {
            mode: PermissionMode::Ask,
            requested: PermissionMode::Auto,
            source: PermissionClampSource::AutoDefault,
        })
    );
    for (subagent, caller) in [(false, Some(&caller)), (true, None)] {
        request.subagent = subagent;
        let (planned, _) = SupervisedPlan {
            request: &request,
            caller,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(launch.cell.launch.mode, Some(PermissionMode::Auto));
        assert!(launch.permission_clamp.is_none());
    }
}

#[test]
fn supervised_permission_cap_maps_modes_by_child_kind() {
    use PermissionMode::{Ask, Auto, Plan, Yolo};
    let dir = tempfile::tempdir().unwrap();
    let machine = MachineConfig::default();
    for (parent_kind, parent, child_kind, explicit, expected) in [
        ("claude", Ask, "pi", None, Yolo),
        ("claude", Ask, "pi", Some(Yolo), Yolo),
        ("claude", Plan, "opencode", None, Auto),
        ("claude", Ask, "opencode", Some(Ask), Auto),
        ("opencode", Auto, "claude", None, Auto),
    ] {
        let mut caller = AgentState::stub(parent_kind, "parent", AgentStatus::Running);
        caller.mode = Some(parent);
        let mut request = supervised_request(child_kind, "work");
        request.subagent = true;
        request.seat.mode = explicit;
        let (planned, _) = SupervisedPlan {
            request: &request,
            caller: Some(&caller),
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(launch.cell.launch.mode, Some(expected));
        assert_eq!(
            launch.cell.args,
            crate::agents::find_definition(child_kind)
                .unwrap()
                .spec()
                .launch
                .permission_args(expected)
        );
        assert_eq!(launch.permission_clamp, None, "{child_kind} under {parent}");
    }
    let mut caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.mode = Some(Auto);
    let mut request = supervised_request("opencode", "work");
    request.subagent = true;
    request.seat.mode = Some(Yolo);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    assert!(
        planned
            .unwrap_err()
            .to_string()
            .contains("requested yolo mode exceeds parent mode auto")
    );
}

#[test]
fn supervised_permission_cap_identifies_profile_and_mode_cell_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.subagents.profiles.0.insert(
        "worker".into(),
        configured_profile("codex", Some(PermissionMode::Yolo), None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "codex".into(),
        configured_profile("codex", None, None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "claude-yolo".into(),
        configured_profile("codex", Some(PermissionMode::Yolo), None, None, None),
    );
    let caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    for (spec, source) in [
        ("worker", PermissionClampSource::ProfileDefault),
        ("codex-yolo", PermissionClampSource::ModeCell),
        ("claude-yolo", PermissionClampSource::ProfileDefault),
    ] {
        let mut request = supervised_request(spec, "work");
        request.subagent = true;
        let (planned, _) = SupervisedPlan {
            request: &request,
            caller: Some(&caller),
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(launch.cell.launch.mode, Some(PermissionMode::Auto));
        assert_eq!(
            launch.permission_clamp,
            Some(PermissionClamp {
                mode: PermissionMode::Auto,
                requested: PermissionMode::Yolo,
                source,
            })
        );
        assert_eq!(
            launch.cell.args,
            crate::agents::find_definition("codex")
                .unwrap()
                .spec()
                .launch
                .permission_args(PermissionMode::Auto)
        );
    }
}

#[test]
fn supervised_permission_cap_keeps_passthrough_vectors_but_records_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = supervised_request("codex-yolo", "work");
    request.subagent = true;
    request.passthrough = vec!["--dangerously-bypass-approvals-and-sandbox".into()];
    let mut caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.mode = Some(PermissionMode::Ask);
    let (planned, _) = SupervisedPlan {
        request: &request,
        caller: Some(&caller),
        lane: None,
        parent_isolation: None,
        machine: &MachineConfig::default(),
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(launch.cell.launch.mode, None);
    let mut expected = crate::agents::find_definition("codex")
        .unwrap()
        .spec()
        .launch
        .permission_args(PermissionMode::Ask);
    expected.extend(request.passthrough.clone());
    assert_eq!(launch.cell.args, expected);
}

#[test]
fn supervised_yolo_sandbox_note_only_offers_a_possible_host_override() {
    use Isolation::{Host, Sandbox, Scoped};
    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.isolation = Scoped;
    let mut request = supervised_request("codex", "work");
    request.subagent = true;
    request.seat.mode = Some(PermissionMode::Yolo);
    let mut caller = AgentState::stub("claude", "parent", AgentStatus::Running);
    caller.mode = Some(PermissionMode::Yolo);
    let cases = [
        (Some(Host), None, true),
        (None, None, true),
        (Some(Scoped), None, true),
        (Some(Host), Some(Host), false),
        (Some(Scoped), Some(Host), false),
        (Some(Sandbox), None, false),
    ];
    let actual: Vec<_> = cases
        .into_iter()
        .map(|(parent_isolation, child_isolation, _)| {
            request.seat.isolation = child_isolation;
            let (planned, _) = SupervisedPlan {
                request: &request,
                caller: Some(&caller),
                lane: None,
                parent_isolation,
                machine: &machine,
            }
            .run(dir.path());
            let launch = planned.unwrap();
            assert_eq!(launch.cell.launch.mode, Some(PermissionMode::Yolo));
            assert_eq!(
                launch.cell.args,
                ["--dangerously-bypass-approvals-and-sandbox"]
            );
            (parent_isolation, child_isolation, launch.yolo_sandbox)
        })
        .collect();
    assert_eq!(actual, cases);
}

#[test]
fn supervised_finalize_refusal_keeps_its_warnings() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut machine = MachineConfig::default();
    machine.agents.profiles.0.insert(
        "coder".to_owned(),
        Profile {
            code_mode: Some(crate::agents::Toggle::On),
            ..configured_profile("grok", None, None, None, None)
        },
    );
    let mut request = supervised_request("coder", "work");
    request.seat.max_turns = Some(3);
    let (planned, warnings) = SupervisedPlan {
        request: &request,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let err = planned.expect_err("grok rejects max turns");
    assert_eq!(err.to_string(), "grok does not support --max-turns");
    assert_eq!(
        warnings.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["warning: `coder` code-mode is unsupported on grok; launching without it"]
    );
}

#[test]
fn harness_pin_and_model_routing_through_supervised_entry() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("agents")).unwrap();
    std::fs::create_dir(root.path().join("subagents")).unwrap();
    for (rel, content) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\n---\nClaude house.",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\n---\nCodex house.",
        ),
        (
            "agents/antigravity.md",
            "---\ndescription: Antigravity base\n---\nAntigravity house.",
        ),
        (
            "agents/opencode.md",
            "---\ndescription: OpenCode base\n---\nOpenCode house.",
        ),
        (
            "agents/tiered_worker.md",
            "---\ndescription: Tiered worker\nharness: claude\ntier: senior\neffort: medium\n\
             tools: [Bash]\n---\nWorker craft.",
        ),
        (
            "subagents/advisor.md",
            "---\ndescription: Advisor\nharness: antigravity\nmodel: neon\neffort: high\n\
             fast: on\nisolation: sandbox\ntools: [Read, Grep]\n---\nAdvisor craft.",
        ),
        (
            "subagents/explorer.md",
            "---\ndescription: Explorer\nharness: claude\nmodel: sonnet\neffort: medium\n\
             tools: [Read, Grep]\n---\nExplorer craft.",
        ),
        (
            "subagents/finder.md",
            "---\ndescription: Finder\nharness: codex\nmodel: astra\neffort: low\n\
             tools: [Read, Grep]\n---\nFinder craft.",
        ),
    ] {
        std::fs::write(root.path().join(rel), content).unwrap();
    }
    let mut machine = MachineConfig::default();
    let definitions = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    assert!(definitions.errors.is_empty(), "{:?}", definitions.errors);
    machine.agents.profiles = definitions.agent_profiles;
    machine.subagents.profiles = definitions.subagent_profiles;

    let plan_sub = |spec: &str, harness: Option<&str>, model: Option<&str>| {
        let mut request = supervised_request(spec, "Advise.");
        request.subagent = true;
        request.seat.harness = harness.map(|n| crate::agents::resolve_harness(n).unwrap());
        request.seat.model = model.map(str::to_owned);
        SupervisedPlan {
            request: &request,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(root.path())
    };

    let (codex_refused, _) = plan_sub("advisor", Some("codex"), None);
    let err = codex_refused
        .expect_err("advisor --harness codex without model must refuse")
        .to_string();
    assert!(
        err.contains("Subagent profile `advisor` runs `neon`, an Antigravity model")
            && err.contains("`harness` alone does not change the model"),
        "expected advisor needs-model refusal, got: {err}"
    );

    let (codex_ok, codex_warnings) = plan_sub("advisor", Some("codex"), Some("astra"));
    let codex_ok = codex_ok.expect("advisor --harness codex --model astra");
    assert_eq!(codex_ok.cell.kind.as_str(), "codex");
    assert_eq!(codex_ok.cell.launch.model.as_deref(), Some("astra"));
    assert_eq!(codex_ok.cell.launch.fast, Some(true));
    assert_eq!(codex_ok.cell.launch.effort.as_deref(), Some("high"));
    let codex_record = codex_ok.cell.launch.record.as_ref().unwrap();
    assert_eq!(codex_record.harness.as_deref(), Some("codex"));
    assert_eq!(codex_record.agent, None);
    assert!(codex_warnings.is_empty(), "{codex_warnings:?}");

    let (oc_alone, _) = plan_sub("explorer", Some("opencode"), None);
    assert!(
        oc_alone
            .expect_err("explorer --harness opencode alone must refuse")
            .to_string()
            .contains("Subagent profile `explorer` runs `sonnet`, a Claude model")
    );
    let (oc, oc_warnings) = plan_sub("explorer", Some("opencode"), Some("sonnet"));
    let oc = oc.expect("explorer --harness opencode --model sonnet");
    assert_eq!(oc.cell.kind.as_str(), "opencode");
    assert_eq!(oc.cell.launch.model.as_deref(), Some("sonnet"));
    let oc_record = oc.cell.launch.record.as_ref().unwrap();
    assert_eq!(oc_record.harness.as_deref(), Some("opencode"));
    assert_eq!(oc_record.agent, None);
    assert!(
        oc_warnings.iter().all(|warning| matches!(
            warning,
            LaunchFinalizeWarning::CellNotice {
                notice: crate::harness::spec::CellNotice::ToolsNotApplied,
                ..
            }
        )),
        "{oc_warnings:?}"
    );

    let (finder_neon, _) = plan_sub("finder", None, Some("neon"));
    let finder_neon = finder_neon.expect("finder --model neon");
    assert_eq!(finder_neon.cell.kind.as_str(), "antigravity");
    assert_eq!(finder_neon.cell.launch.model.as_deref(), Some("neon"));
    assert_eq!(finder_neon.cell.launch.effort.as_deref(), Some("low"));
    assert!(
        finder_neon
            .cell
            .system_prompt_file
            .as_ref()
            .unwrap()
            .origin()
            .ends_with("agents/antigravity.md")
    );

    let mut tier_req = supervised_request("tiered_worker", "Work.");
    tier_req.seat.harness = Some(crate::agents::resolve_harness("codex").unwrap());
    let (tier_alone, _) = SupervisedPlan {
        request: &tier_req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(root.path());
    assert!(
        tier_alone
            .expect_err("tiered_worker --harness codex alone must refuse")
            .to_string()
            .contains("Agent profile `tiered_worker` runs the senior tier")
    );
    tier_req.seat.model = Some(crate::config::tiers::ModelTier::Senior.to_string());
    let (tiered_codex, _) = SupervisedPlan {
        request: &tier_req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(root.path());
    let tiered_codex = tiered_codex.unwrap();
    assert_eq!(tiered_codex.cell.kind.as_str(), "codex");
    assert!(tiered_codex.cell.launch.tier.is_some());
    let tc_record = tiered_codex.cell.launch.record.as_ref().unwrap();
    assert_eq!(tc_record.harness.as_deref(), Some("codex"));
    assert_eq!(tc_record.agent, None);

    let (mismatch, _) = plan_sub("advisor", Some("codex"), Some("neon"));
    let mismatch_err = mismatch
        .expect_err("cross-provider --harness + --model must refuse")
        .to_string();
    assert!(
        mismatch_err.contains("codex") && mismatch_err.contains("neon"),
        "{mismatch_err}"
    );

    std::fs::remove_file(root.path().join("agents/antigravity.md")).unwrap();
    let defs_no_agy = crate::config::definitions::load(
        root.path(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &root.path().join("config.toml"),
        &machine.tiers,
        None,
    );
    let mut machine_no_agy = MachineConfig::default();
    machine_no_agy.agents.profiles = defs_no_agy.agent_profiles;
    machine_no_agy.subagents.profiles = defs_no_agy.subagent_profiles;
    let mut no_agy_req = supervised_request("finder", "Find.");
    no_agy_req.subagent = true;
    no_agy_req.seat.model = Some("neon".into());
    let (no_agy, _) = SupervisedPlan {
        request: &no_agy_req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine_no_agy,
    }
    .run(root.path());
    let no_agy = no_agy.expect("--model onto the built-in antigravity base launches");
    assert_eq!(
        no_agy
            .cell
            .system_prompt_file
            .as_ref()
            .map(|source| source.origin()),
        Some(Path::new("built-in harness base antigravity"))
    );
}

#[test]
fn model_inherit_supervised_launch_rules() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("agents")).unwrap();
    std::fs::create_dir_all(root.path().join("subagents")).unwrap();
    std::fs::write(
        root.path().join("agents/claude.md"),
        "---\ndescription: Claude base.\nmodel: sonnet\ntools: [Read]\n---\nClaude base.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("agents/codex.md"),
        "---\ndescription: Codex base.\n---\nCodex base.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/general.md"),
        "---\ndescription: General.\nmodel: inherit\neffort: low\ncapabilities: [read]\n---\nGeneral worker.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/default_effort.md"),
        "---\ndescription: Default effort.\nmodel: inherit\ncapabilities: [read]\n---\nDefault effort worker.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/pinned_claude.md"),
        "---\ndescription: Pinned claude.\nharness: claude\nmodel: inherit\n---\nPinned worker.",
    )
    .unwrap();
    std::fs::write(
        root.path().join("subagents/pinned_codex.md"),
        "---\ndescription: Pinned codex.\nharness: codex\nmodel: inherit\ncapabilities: [read]\n---\nPinned codex.",
    )
    .unwrap();
    let machine =
        MachineConfig::parse_text(&root.path().join("config.toml"), "", root.path()).unwrap();

    let run = |request: &SupervisedRunRequest, caller: Option<&AgentState>| {
        SupervisedPlan {
            request,
            caller,
            lane: None,
            parent_isolation: Some(Isolation::Host),
            machine: &machine,
        }
        .run(root.path())
        .0
    };

    let mut claude_parent = crate::testkit::agent_state("claude", "p1", Timestamp::UNIX_EPOCH);
    claude_parent.model = Some("claude-opus-4-8".to_owned());
    claude_parent.attach_context(Some(crate::agents::AgentContext {
        model_id: Some("claude-sonnet-4-6".to_owned()),
        effort: Some("xhigh".to_owned()),
        ..crate::agents::AgentContext::new("claude", Timestamp::UNIX_EPOCH)
    }));
    let subagent_req = |spec: &str| {
        SupervisedRunRequest::subagent(SeatRequest::for_profile(spec), "check".to_owned())
    };
    let req = subagent_req("general");
    let planned = run(&req, Some(&claude_parent)).expect("rule 1");
    assert_eq!(planned.cell.kind.as_str(), "claude");
    assert_eq!(
        planned.cell.launch.model.as_deref(),
        Some("claude-sonnet-4-6")
    );
    assert_eq!(planned.cell.launch.effort.as_deref(), Some("low"));
    assert!(
        !planned.cell.args.iter().any(|arg| arg == "inherit"),
        "{:?}",
        planned.cell.args
    );
    let record = planned.cell.launch.record.as_ref().expect("record");
    assert_eq!(record.model.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(record.effort.as_deref(), Some("low"));
    assert_eq!(record.agent, None);

    let req_def = subagent_req("default_effort");
    let planned_def = run(&req_def, Some(&claude_parent)).expect("rule 7 default effort");
    assert_eq!(planned_def.cell.launch.effort.as_deref(), Some("xhigh"));

    let mut pi_parent = crate::testkit::agent_state("pi", "p-pi", Timestamp::UNIX_EPOCH);
    pi_parent.attach_context(Some(crate::agents::AgentContext {
        model_id: Some("claude-opus-4-6".to_owned()),
        model_provider: Some("anthropic".to_owned()),
        sub_provider: Some("anthropic".to_owned()),
        ..crate::agents::AgentContext::new("pi", Timestamp::UNIX_EPOCH)
    }));
    let planned_pi = run(&req, Some(&pi_parent)).expect("pi parent inherits");
    assert_eq!(planned_pi.cell.kind.as_str(), "pi");
    assert_eq!(
        planned_pi.cell.launch.model.as_deref(),
        Some("anthropic/claude-opus-4-6")
    );

    let req_pinned = subagent_req("pinned_claude");
    let planned_pinned = run(&req_pinned, Some(&claude_parent)).expect("rule 2");
    assert_eq!(planned_pinned.cell.kind.as_str(), "claude");
    assert_eq!(
        planned_pinned.cell.launch.model.as_deref(),
        Some("claude-sonnet-4-6")
    );

    let claude_empty = crate::testkit::agent_state("claude", "p-empty", Timestamp::UNIX_EPOCH);
    let planned_empty = run(&req, Some(&claude_empty)).expect("rule 3 claude base");
    assert_eq!(planned_empty.cell.kind.as_str(), "claude");
    assert_eq!(planned_empty.cell.launch.model.as_deref(), Some("sonnet"));
    let codex_empty = crate::testkit::agent_state("codex", "p-codex", Timestamp::UNIX_EPOCH);
    let planned_codex_empty = run(&req, Some(&codex_empty)).expect("rule 3 codex no base");
    assert_eq!(planned_codex_empty.cell.kind.as_str(), "codex");

    let req_mismatch = subagent_req("pinned_codex");
    let err_pinned = run(&req_mismatch, Some(&claude_parent))
        .expect_err("rule 4 pinned mismatch")
        .to_string();
    assert!(
        err_pinned.contains("codex") && err_pinned.contains("claude"),
        "{err_pinned}"
    );

    for (parent, harness) in [
        (&claude_parent, "codex"),
        (&claude_parent, "pi"),
        (&pi_parent, "codex"),
        (&pi_parent, "pi"),
    ] {
        let mut req_harness = subagent_req("general");
        req_harness.seat.harness = Some(crate::agents::resolve_harness(harness).unwrap());
        let err_harness = run(&req_harness, Some(parent))
            .expect_err("harness alone on model: inherit must refuse")
            .to_string();
        assert!(
            err_harness.contains("Subagent profile `general` inherits your model"),
            "{harness}: {err_harness}"
        );
    }

    let mut req_claude_to_pi = subagent_req("general");
    req_claude_to_pi.seat.harness = Some(crate::agents::resolve_harness("pi").unwrap());
    req_claude_to_pi.seat.model = Some("claude-sonnet-4-6".to_owned());
    let planned_claude_to_pi = run(&req_claude_to_pi, Some(&claude_parent))
        .expect("Claude parent + --harness pi --model claude-sonnet-4-6 launches");
    assert_eq!(planned_claude_to_pi.cell.kind.as_str(), "pi");
    assert_eq!(
        planned_claude_to_pi.cell.launch.model.as_deref(),
        Some("claude-sonnet-4-6")
    );

    let mut req_incompat = subagent_req("general");
    req_incompat.seat.harness = Some(crate::agents::resolve_harness("codex").unwrap());
    req_incompat.seat.model = Some("claude-opus-4-6".to_owned());
    let err_incompat = run(&req_incompat, Some(&pi_parent))
        .expect_err("--harness codex --model claude-opus-4-6 must refuse")
        .to_string();
    assert!(
        err_incompat.contains("`claude-opus-4-6` is a Claude model")
            && err_incompat.contains("harness `codex` cannot run it"),
        "{err_incompat}"
    );

    let mut req_override = subagent_req("general");
    req_override.seat.model = Some("gpt-5.5".to_owned());
    let planned_override = run(&req_override, Some(&claude_parent)).expect("rule 5");
    assert_eq!(planned_override.cell.kind.as_str(), "codex");
    assert_eq!(
        planned_override.cell.launch.model.as_deref(),
        Some("gpt-5.5")
    );

    let mut top_pinned = supervised_request("pinned_claude", "check");
    top_pinned.subagent_profile = true;
    let planned_top = run(&top_pinned, Some(&claude_parent)).expect("rule 6 pinned no parent");
    assert_eq!(planned_top.cell.kind.as_str(), "claude");
    assert_eq!(planned_top.cell.launch.model.as_deref(), Some("sonnet"));
    assert!(!planned_top.cell.args.iter().any(|arg| arg == "inherit"));

    let mut top_kindless = supervised_request("general", "check");
    top_kindless.subagent_profile = true;
    let err_top = run(&top_kindless, Some(&claude_parent))
        .expect_err("rule 6 kindless no parent refuses")
        .to_string();
    assert!(
        err_top.contains("pass `--model`") && !err_top.contains("--tier"),
        "{err_top}"
    );

    top_kindless.seat.harness = Some(crate::agents::resolve_harness("claude").unwrap());
    let err_top_harness_alone = run(&top_kindless, None)
        .expect_err("rule 6 kindless with --harness alone refuses")
        .to_string();
    assert!(
        err_top_harness_alone.contains("Subagent profile `general` inherits your model"),
        "{err_top_harness_alone}"
    );
    top_kindless.seat.model = Some("sonnet".to_owned());
    let planned_top_harness =
        run(&top_kindless, None).expect("rule 6 kindless with --harness + --model");
    assert_eq!(planned_top_harness.cell.kind.as_str(), "claude");
    assert_eq!(
        planned_top_harness.cell.launch.model.as_deref(),
        Some("sonnet")
    );

    let mut agy_parent = crate::testkit::agent_state("antigravity", "p-agy", Timestamp::UNIX_EPOCH);
    let planned_agy_empty = run(&req, Some(&agy_parent)).expect("unopted parent with no model");
    assert_eq!(planned_agy_empty.cell.kind.as_str(), "antigravity");
    agy_parent.model = Some("Gemini 4 Neon".to_owned());
    let err_agy = run(&req, Some(&agy_parent))
        .expect_err("rule 10 unsupported parent holding a model refuses")
        .to_string();
    assert!(
        err_agy.contains("antigravity") && err_agy.contains("model"),
        "{err_agy}"
    );

    let mut req_flag_inherit = subagent_req("pinned_claude");
    req_flag_inherit.seat.model = Some("inherit".to_owned());
    let err_flag = run(&req_flag_inherit, Some(&claude_parent))
        .expect_err("rule 11 --model inherit refuses")
        .to_string();
    assert!(err_flag.contains("not a launch model"), "{err_flag}");
}

#[test]
fn auto_approve_child_ceiling_enforces_rank_between_auto_and_yolo() {
    use PermissionMode::{Auto, AutoApprove, Yolo};

    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.subagents.profiles.0.insert(
        "aa_worker".into(),
        configured_profile("claude", Some(AutoApprove), None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "yolo_worker".into(),
        configured_profile("claude", Some(Yolo), None, None, None),
    );

    let mut auto_parent = AgentState::stub("claude", "parent", AgentStatus::Running);
    auto_parent.mode = Some(Auto);
    let mut explicit_aa = supervised_request("claude", "work");
    explicit_aa.subagent = true;
    explicit_aa.seat.mode = Some(AutoApprove);
    let (planned, _) = SupervisedPlan {
        request: &explicit_aa,
        caller: Some(&auto_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let err = planned.unwrap_err().to_string();
    assert!(
        err.contains("requested auto-approve mode exceeds parent mode auto")
            && err.contains("--auto-approve or a mode: auto-approve definition"),
        "{err}"
    );

    for (spec, source) in [
        ("aa_worker", PermissionClampSource::ProfileDefault),
        ("claude-auto-approve", PermissionClampSource::ModeCell),
    ] {
        let mut req = supervised_request(spec, "work");
        req.subagent = true;
        let (planned, _) = SupervisedPlan {
            request: &req,
            caller: Some(&auto_parent),
            lane: None,
            parent_isolation: None,
            machine: &machine,
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(launch.cell.launch.mode, Some(Auto), "{spec}");
        assert_eq!(
            launch.permission_clamp,
            Some(PermissionClamp {
                mode: Auto,
                requested: AutoApprove,
                source,
            }),
            "{spec}"
        );
    }

    let mut aa_parent = AgentState::stub("claude", "parent-aa", AgentStatus::Running);
    aa_parent.mode = Some(AutoApprove);
    let (planned, _) = SupervisedPlan {
        request: &explicit_aa,
        caller: Some(&aa_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(launch.cell.launch.mode, Some(AutoApprove));
    assert_eq!(launch.permission_clamp, None);

    let mut explicit_yolo = supervised_request("claude", "work");
    explicit_yolo.subagent = true;
    explicit_yolo.seat.mode = Some(Yolo);
    let (planned, _) = SupervisedPlan {
        request: &explicit_yolo,
        caller: Some(&aa_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let err = planned.unwrap_err().to_string();
    assert!(
        err.contains("requested yolo mode exceeds parent mode auto-approve")
            && err.contains("--yolo or a mode: yolo definition"),
        "{err}"
    );

    let mut default_yolo = supervised_request("yolo_worker", "work");
    default_yolo.subagent = true;
    let (planned, _) = SupervisedPlan {
        request: &default_yolo,
        caller: Some(&aa_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(launch.cell.launch.mode, Some(AutoApprove));
    assert_eq!(
        launch.permission_clamp,
        Some(PermissionClamp {
            mode: AutoApprove,
            requested: Yolo,
            source: PermissionClampSource::ProfileDefault,
        })
    );

    let mut yolo_parent = AgentState::stub("claude", "parent-y", AgentStatus::Running);
    yolo_parent.mode = Some(Yolo);
    let (planned, _) = SupervisedPlan {
        request: &explicit_aa,
        caller: Some(&yolo_parent),
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    assert_eq!(planned.unwrap().cell.launch.mode, Some(AutoApprove));

    let claude = AgentKind::new_unchecked("claude");
    assert!(check_child_permission_mode(&claude, Some(Auto), Some(AutoApprove)).is_err());
    assert!(check_child_permission_mode(&claude, Some(AutoApprove), Some(AutoApprove)).is_ok());
    assert!(check_child_permission_mode(&claude, Some(AutoApprove), Some(Yolo)).is_err());
    assert!(check_child_permission_mode(&claude, Some(Yolo), Some(AutoApprove)).is_ok());
}

#[test]
fn auto_approve_launch_keeps_eligible_kinds_and_warns_ineligible_kinds() {
    use PermissionMode::{Auto, AutoApprove, Yolo};

    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.isolation = Isolation::Sandbox;

    let mut req = supervised_request("claude", "work");
    req.seat.mode = Some(AutoApprove);
    let (planned, warnings) = SupervisedPlan {
        request: &req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(launch.cell.launch.mode, Some(AutoApprove));
    assert_eq!(
        launch.cell.args,
        crate::agents::find_definition("claude")
            .unwrap()
            .spec()
            .launch
            .permission_args(Auto)
    );
    assert!(!launch.yolo_sandbox);
    assert!(
        !warnings
            .iter()
            .any(|w| matches!(w, LaunchFinalizeWarning::PermissionModeRemapped { .. })),
        "Claude should not emit remap warning: {warnings:?}"
    );

    let mut req = supervised_request("antigravity", "work");
    req.seat.mode = Some(AutoApprove);
    let (planned, warnings) = SupervisedPlan {
        request: &req,
        caller: None,
        lane: None,
        parent_isolation: None,
        machine: &machine,
    }
    .run(dir.path());
    let launch = planned.unwrap();
    assert_eq!(launch.cell.launch.mode, Some(AutoApprove));
    assert_eq!(
        launch.cell.args,
        crate::agents::find_definition("antigravity")
            .unwrap()
            .spec()
            .launch
            .permission_args(Auto)
    );
    assert!(!launch.yolo_sandbox);
    assert!(
        !warnings
            .iter()
            .any(|w| matches!(w, LaunchFinalizeWarning::PermissionModeRemapped { .. })),
        "Antigravity should not emit remap warning: {warnings:?}"
    );

    let group_actual: Vec<_> = [
        "pi", "omp", "opencode", "deepseek", "copilot", "qwen", "qoder", "kimi", "hermes", "muse",
        "kiro",
    ]
    .into_iter()
    .map(|kind| {
        let mut req = supervised_request(kind, "work");
        req.seat.mode = Some(AutoApprove);
        let (planned, warnings) = SupervisedPlan {
            request: &req,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &MachineConfig::default(),
        }
        .run(dir.path());
        let launch = planned.unwrap();
        let expected_args = crate::agents::find_definition(kind)
            .unwrap()
            .spec()
            .launch
            .permission_args(Yolo);
        let rendered: Vec<String> = warnings.iter().map(ToString::to_string).collect();
        (
            kind,
            launch.cell.launch.mode,
            launch.cell.args == expected_args,
            rendered.iter().any(|line| {
                line == &format!("warning: `{kind}`: auto-approve runs as yolo on {kind}")
            }),
            rendered.iter().any(|line| {
                line.contains("stays manual")
                    || line.contains("has no permission prompts")
                    || line.contains("launching in yolo mode")
            }),
        )
    })
    .collect();
    let group_expected: Vec<_> = [
        "pi", "omp", "opencode", "deepseek", "copilot", "qwen", "qoder", "kimi", "hermes", "muse",
        "kiro",
    ]
    .into_iter()
    .map(|kind| (kind, Some(AutoApprove), true, true, false))
    .collect();
    assert_eq!(group_actual, group_expected);

    for kind in ["codex", "grok", "droid", "amp", "minimax"] {
        let mut req = supervised_request(kind, "work");
        req.seat.mode = Some(AutoApprove);
        let (planned, warnings) = SupervisedPlan {
            request: &req,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &MachineConfig::default(),
        }
        .run(dir.path());
        let launch = planned.unwrap();
        assert_eq!(launch.cell.launch.mode, Some(Auto), "{kind}");
        let rendered: Vec<String> = warnings.iter().map(ToString::to_string).collect();
        assert!(
            rendered.iter().any(|line| {
                line.contains(kind)
                    && line.contains("no delayed press and no yolo transport")
                    && line.contains("stays manual")
                    && line.contains("launching in auto mode")
            }),
            "{kind}: expected manual remap warning, got {rendered:?}"
        );
    }
}

#[test]
fn auto_approve_cross_kind_child_ceiling_and_scoped_yolo_notice() {
    use Isolation::Scoped;
    use PermissionMode::{Auto, AutoApprove, Yolo};

    let dir = tempfile::tempdir().unwrap();
    let mut machine = MachineConfig::default();
    machine.agents.isolation = Scoped;
    machine.subagents.profiles.0.insert(
        "claude_yolo".to_owned(),
        configured_profile("claude", Some(Yolo), None, None, None),
    );
    machine.subagents.profiles.0.insert(
        "kiro_yolo".to_owned(),
        configured_profile("kiro", Some(Yolo), None, None, None),
    );

    let run_case = |parent_kind: &str,
                    parent_mode: PermissionMode,
                    child_spec: &str,
                    explicit: Option<PermissionMode>| {
        let mut caller = AgentState::stub(parent_kind, "parent", AgentStatus::Running);
        caller.mode = Some(parent_mode);
        let mut req = supervised_request(child_spec, "work");
        req.subagent = true;
        req.seat.mode = explicit;
        let (planned, warnings) = SupervisedPlan {
            request: &req,
            caller: Some(&caller),
            lane: None,
            parent_isolation: Some(Scoped),
            machine: &machine,
        }
        .run(dir.path());
        match planned {
            Ok(launch) => Ok((
                launch.cell.launch.mode,
                launch.cell.args.clone(),
                launch.permission_clamp.as_ref().map(|c| c.mode),
                launch.yolo_sandbox,
                warnings.iter().any(|w| {
                    w.to_string().contains(&format!(
                        "auto-approve runs as yolo on {}",
                        launch.cell.kind
                    ))
                }),
            )),
            Err(err) => Err(err.to_string().contains("exceeds parent mode")),
        }
    };

    let claude_auto_args = crate::agents::find_definition("claude")
        .unwrap()
        .spec()
        .launch
        .permission_args(Auto);
    let kiro_yolo_args = crate::agents::find_definition("kiro")
        .unwrap()
        .spec()
        .launch
        .permission_args(Yolo);

    let actual = vec![
        (
            "pi(aa)->claude(aa)",
            run_case("pi", AutoApprove, "claude", Some(AutoApprove)),
        ),
        (
            "pi(aa)->claude_yolo(default)",
            run_case("pi", AutoApprove, "claude_yolo", None),
        ),
        (
            "pi(aa)->claude(yolo)",
            run_case("pi", AutoApprove, "claude", Some(Yolo)),
        ),
        (
            "claude(aa)->pi(default)",
            run_case("claude", AutoApprove, "pi", None),
        ),
        (
            "claude(aa)->pi(aa)",
            run_case("claude", AutoApprove, "pi", Some(AutoApprove)),
        ),
        (
            "claude(aa)->pi(yolo)",
            run_case("claude", AutoApprove, "pi", Some(Yolo)),
        ),
        (
            "claude(aa)->kiro(aa)",
            run_case("claude", AutoApprove, "kiro", Some(AutoApprove)),
        ),
        (
            "claude(aa)->kiro_yolo(default)",
            run_case("claude", AutoApprove, "kiro_yolo", None),
        ),
        (
            "claude(aa)->kiro(yolo)",
            run_case("claude", AutoApprove, "kiro", Some(Yolo)),
        ),
        (
            "claude(auto)->kiro(aa)",
            run_case("claude", Auto, "kiro", Some(AutoApprove)),
        ),
    ];
    let expected = vec![
        (
            "pi(aa)->claude(aa)",
            Ok((
                Some(AutoApprove),
                claude_auto_args.clone(),
                None,
                false,
                false,
            )),
        ),
        (
            "pi(aa)->claude_yolo(default)",
            Ok((
                Some(AutoApprove),
                claude_auto_args,
                Some(AutoApprove),
                false,
                false,
            )),
        ),
        ("pi(aa)->claude(yolo)", Err(true)),
        (
            "claude(aa)->pi(default)",
            Ok((Some(AutoApprove), Vec::new(), Some(AutoApprove), true, true)),
        ),
        (
            "claude(aa)->pi(aa)",
            Ok((Some(AutoApprove), Vec::new(), None, true, true)),
        ),
        ("claude(aa)->pi(yolo)", Err(true)),
        (
            "claude(aa)->kiro(aa)",
            Ok((Some(AutoApprove), kiro_yolo_args.clone(), None, true, true)),
        ),
        (
            "claude(aa)->kiro_yolo(default)",
            Ok((
                Some(AutoApprove),
                kiro_yolo_args,
                Some(AutoApprove),
                true,
                true,
            )),
        ),
        ("claude(aa)->kiro(yolo)", Err(true)),
        ("claude(auto)->kiro(aa)", Err(true)),
    ];
    assert_eq!(actual, expected);

    let resume_actual = [
        ("claude", Some(AutoApprove), Some(AutoApprove)),
        ("claude", Some(AutoApprove), Some(Yolo)),
        ("pi", Some(AutoApprove), Some(AutoApprove)),
        ("pi", Some(AutoApprove), Some(Yolo)),
        ("pi", Some(AutoApprove), None),
        ("kiro", Some(AutoApprove), Some(AutoApprove)),
        ("kiro", Some(AutoApprove), Some(Yolo)),
        ("kiro", Some(Auto), Some(AutoApprove)),
    ]
    .map(|(kind, parent, child)| {
        (
            kind,
            parent,
            child,
            check_child_permission_mode(&AgentKind::new_unchecked(kind), parent, child).is_ok(),
        )
    });
    assert_eq!(
        resume_actual,
        [
            ("claude", Some(AutoApprove), Some(AutoApprove), true),
            ("claude", Some(AutoApprove), Some(Yolo), false),
            ("pi", Some(AutoApprove), Some(AutoApprove), true),
            ("pi", Some(AutoApprove), Some(Yolo), false),
            ("pi", Some(AutoApprove), None, false),
            ("kiro", Some(AutoApprove), Some(AutoApprove), true),
            ("kiro", Some(AutoApprove), Some(Yolo), false),
            ("kiro", Some(Auto), Some(AutoApprove), false),
        ]
    );
}

#[test]
fn all_unavailable_tier_seat_carries_non_durable_walk_trace_without_recording_a_move() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let cache_root = dir.path().join(".rimz-test");
    let config_home = dir.path().join("config-home");
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    std::fs::create_dir_all(config_home.join("agents")).unwrap();
    for (rel, content) in [
        (
            "agents/claude.md",
            "---\ndescription: Claude base\n---\nBase.",
        ),
        (
            "agents/codex.md",
            "---\ndescription: Codex base\n---\nBase.",
        ),
        (
            "agents/worker.md",
            "---\ndescription: Worker\ntier: senior\ntools: [Read]\n---\nWork.",
        ),
    ] {
        std::fs::write(config_home.join(rel), content).unwrap();
    }
    let machine =
        MachineConfig::parse_text(&config_home.join("config.toml"), "", &config_home).unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, &workspace.project_root, &config_home)
            .unwrap();
    let probed_ms: u64 = 1_700_000_000_000;
    let now = Timestamp::from_millisecond(probed_ms as i64 + 5_000).unwrap();
    let reset: Timestamp = "2099-01-01T00:00:00Z".parse().unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.shared_accounts_path(),
        &crate::agents::account::AccountsCache {
            logins: [
                (
                    "claude@default".parse().unwrap(),
                    provider_record(
                        Some(crate::agents::account::RecordedLogin::LoggedOut),
                        probed_ms,
                        true,
                        Some(probed_ms),
                    ),
                ),
                (
                    "codex@default".parse().unwrap(),
                    provider_record(
                        Some(crate::agents::account::RecordedLogin::LoggedIn),
                        probed_ms,
                        true,
                        Some(probed_ms),
                    ),
                ),
            ]
            .into(),
        },
    )
    .unwrap();
    crate::disk::atomic::write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &crate::agents::account::RateLimitsCache {
            entries: [(
                LoginKey::default_for(AgentKind::new_unchecked("codex")).into(),
                crate::agents::account::RateLimitCacheEntry {
                    limits: crate::agents::AgentRateLimits {
                        windows: vec![crate::agents::RateLimitWindow {
                            used_percentage: Some(100),
                            resets_at: Some(reset),
                            duration_mins: Some(300),
                            ..Default::default()
                        }],
                    },
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        },
    )
    .unwrap();

    let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
    let request = SeatRequest::for_profile("worker");
    let knobs = LaunchKnobs::default();
    let layout_pass = resolve_layout_pass(
        &LayoutPassRequest {
            seat: &request,
            knobs: &knobs,
            scope: ProfileScope::Agents,
            prompt: None,
            budget: None,
            lane: None,
            enforce_name_cardinality: false,
            embedded: EmbeddedAdmission::None,
            teams_scene: false,
            one_seat: true,
            single_agent_only: false,
            call: None,
            leader_default_mode: None,
            disallow_team: false,
            cohort_probe: None,
        },
        None,
        &machine,
        &effective,
        &facts,
    )
    .expect("resolve layout pass");
    assert_eq!(layout_pass.seats.len(), 1);

    let supervised = resolve_seat(
        &request,
        SeatContext::Supervised(SupervisedSeatContext {
            prompt: "work",
            subagent: false,
            subagent_profile: false,
            background: false,
            team_seat_alone: false,
            call: None,
            knobs: &knobs,
            caller: None,
            lane: None,
            parent_isolation: None,
            machine: &machine,
            effective: &effective,
            embedded: EmbeddedAdmission::None,
        }),
        &facts,
    )
    .expect("resolve supervised seat");

    let expected_passes = vec![
        crate::config::tiers::TierWalkPass::Unavailable {
            model: "astra".into(),
            reason: TierSkipReason::Exhausted { until: Some(reset) },
        },
        crate::config::tiers::TierWalkPass::Unavailable {
            model: "fable".into(),
            reason: TierSkipReason::LoggedOut,
        },
    ];
    for seat in [&layout_pass.seats[0], &supervised] {
        assert_eq!(seat.cell.kind.as_str(), "claude");
        assert_eq!(seat.cell.launch.model.as_deref(), Some("opus"));
        let stamp = seat.cell.launch.tier.as_ref().expect("tier stamp");
        assert_eq!(stamp.model, "opus");
        assert_eq!(stamp.used_tier, None);
        assert!(stamp.skipped.is_empty());
        assert!(stamp.unbuildable.is_empty());
        assert!(!stamp.moved());
        assert!(
            !seat
                .warnings
                .iter()
                .any(|warning| matches!(warning, LaunchFinalizeWarning::TierMoved { .. }))
        );
        assert_eq!(seat.cell.tier_passes, expected_passes);
        let wire = serde_json::to_value(&seat.cell.launch).unwrap();
        assert!(wire.get("tier_passes").is_none());
        assert!(wire["tier"].get("passes").is_none());
        assert!(wire["tier"].get("skipped").is_none());
    }
}

#[test]
fn seat_own_spec_routing_matches_base_pass_for_team_and_inline_layout() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let cache_root = dir.path().join(".rimz-test");
    let config_home = dir.path().join("config-home");
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    std::fs::create_dir_all(config_home.join("agents")).unwrap();
    std::fs::create_dir_all(config_home.join("teams")).unwrap();
    for (rel, content) in [
        (
            "agents/lead_prof.md",
            "---\ndescription: Lead\ntier: senior\n---\nLead.\n",
        ),
        (
            "agents/worker_prof.md",
            "---\ndescription: Worker\nmodel: gpt-5.4\n---\nWorker.\n",
        ),
        (
            "teams/duo.md",
            "---\ndescription: Fixture team\nstages: [Plan, Build]\nroles:\n  - role: lead\n    profile: lead_prof\n    owns: [Plan]\n  - role: worker\n    profile: worker_prof\n    owns: [Build]\nleader: lead\nlayout: lead,worker,term\n---\nDuo.\n",
        ),
    ] {
        std::fs::write(config_home.join(rel), content).unwrap();
    }
    let machine = MachineConfig::parse_text(
        &config_home.join("config.toml"),
        "[tiers]\nrouting = \"fallback\"\nsenior = [\"opus\", \"astra\"]\n",
        &config_home,
    )
    .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, &workspace.project_root, &config_home)
            .unwrap();

    let now = jiff::Timestamp::from_millisecond(1_700_000_000_000).unwrap();
    let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
    let knobs = LaunchKnobs::default();
    let preset = LaunchPreset::default();

    for spec in ["duo", "claude-yolo,codex:lead"] {
        let seat_req = SeatRequest::for_profile(spec);
        let inputs = seat_req.to_seat_inputs_with_knobs(Some(&knobs));
        let mut selection = super::super::resolve::selection_of(&machine, &inputs.overrides);
        let availability = Arc::clone(&facts.availability);
        selection =
            selection.availability(move |kind, model| availability.unavailable(kind, model));
        let (resolved, _, qualified_spec) = super::super::resolve::qualify_and_resolve(
            None,
            &machine,
            &effective,
            ProfileScope::Agents,
            inputs.spec.as_deref(),
            None,
            &selection,
            EmbeddedAdmission::None,
            false,
        )
        .unwrap();
        let effective_spec = qualified_spec.as_deref().or(inputs.spec.as_deref());
        let (slots, _) = extract_layout_seat_slots(
            &LayoutSlotSource {
                layout: &resolved.layout,
                teams: &resolved.teams,
                team_name: resolved.team_name.as_deref(),
                effective_spec,
                scope: ProfileScope::Agents,
                teams_scene: false,
            },
            &effective,
            &machine.agents.commands,
        );
        let cohort_cells: Vec<(Option<String>, Option<String>)> = resolved
            .layout
            .agent_cells()
            .map(|cell| (cell.launch.team.clone(), cell.launch.profile.clone()))
            .collect();
        let base_cells: Vec<AgentCell> = resolved.layout.agent_cells().cloned().collect();
        assert_eq!(slots.len(), base_cells.len(), "{spec}");
        for (slot_index, (slot, base_cell)) in slots.iter().zip(&base_cells).enumerate() {
            let mut own_req = seat_req.clone();
            own_req.profile = Some(slot.base_profile.clone());
            let own_inputs = own_req.to_seat_inputs_with_knobs(Some(&knobs));
            let ctx = LayoutSeatContext {
                layout: &resolved.layout,
                slot_index,
                slot,
                base_request: &own_req,
                base_state: LayoutSeatBase::Unfinalized,
                cohort_cells: &cohort_cells,
                team_name: resolved.team_name.as_deref(),
                scope: ProfileScope::Agents,
                knobs: &knobs,
                preset: &preset,
                passthrough: &[],
                budget: None,
                default_mode: None,
                disallow_team: false,
                snapshot: None,
                lane: None,
                embedded: EmbeddedAdmission::None,
                machine: &machine,
                effective: &effective,
            };
            let routed_cell = route_layout_seat_alone(&own_req, &own_inputs, &ctx, &facts)
                .unwrap_or_else(|err| panic!("{spec} seat {slot_index} failed: {err}"))
                .cell;
            assert_eq!(
                routed_cell, *base_cell,
                "{spec} seat {slot_index} ({}) routed cell must match base pass",
                slot.base_profile
            );
        }
    }
}

#[test]
fn team_layout_cell_effort_rewrite_preserves_owning_team_lookup_scope() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path().join("repo");
    let config_home = dir.path().join("config-home");
    let cache_root = dir.path().join(".rimz-test");
    std::fs::create_dir_all(repo_root.join(".rimz/agents")).unwrap();
    std::fs::create_dir_all(repo_root.join(".rimz/teams")).unwrap();
    std::fs::create_dir_all(config_home.join("agents")).unwrap();
    std::fs::create_dir_all(config_home.join("teams")).unwrap();
    std::fs::create_dir_all(config_home.join("middleware")).unwrap();

    for (path, content) in [
        (
            config_home.join("agents/lead_prof.md"),
            "---\ndescription: Home lead\nharness: claude\n---\nHome lead.\n",
        ),
        (
            config_home.join("agents/worker.md"),
            "---\ndescription: Home worker\nharness: claude\nmodel: sonnet\n---\nHome worker.\n",
        ),
        (
            config_home.join("teams/home_duo.md"),
            "---\ndescription: Home duo\nstages: [Build]\nroles:\n  - role: lead\n    profile: lead_prof\n    owns: [Build]\nleader: lead\nlayout: lead,worker\n---\nHome duo.\n",
        ),
        (
            repo_root.join(".rimz/agents/repo_lead.md"),
            "---\ndescription: Repo lead\nharness: claude\n---\nRepo lead.\n",
        ),
        (
            repo_root.join(".rimz/agents/worker.md"),
            "---\ndescription: Repo worker\nharness: codex\nmodel: gpt-5.4\n---\nRepo worker.\n",
        ),
        (
            repo_root.join(".rimz/teams/repo_duo.md"),
            "---\ndescription: Repo duo\nstages: [Build]\nroles:\n  - role: lead\n    profile: repo_lead\n    owns: [Build]\nleader: lead\nlayout: lead,worker\n---\nRepo duo.\n",
        ),
        (
            config_home.join("middleware/effort.js"),
            r#"
            export default function (req, _ctx, next) {
                if (req.profile === "worker") {
                    return next({ ...req, effort: "low" });
                }
                return next(req);
            }
            "#,
        ),
    ] {
        std::fs::write(path, content).unwrap();
    }

    crate::trust::grant_with_roots(&repo_root, &config_home).unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&repo_root, None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    let machine = MachineConfig::parse_text(
        &config_home.join("config.toml"),
        "[middleware]\nlaunch = [\"effort\"]\n",
        &config_home,
    )
    .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, &workspace.project_root, &config_home)
            .unwrap();
    let now = Timestamp::from_millisecond(1_700_000_000_000).unwrap();
    let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
    let chain = crate::harness::middleware::Chain::load(
        &config_home.join("middleware"),
        &machine.middleware.launch,
    )
    .unwrap();
    let origin = super::super::middleware::LaunchOriginContext::resolve(
        super::super::Starter::Human,
        None,
        None,
        None,
        false,
        false,
    );
    let ctx_input = super::super::middleware::build_launch_ctx_input(
        &chain,
        super::super::middleware::LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: super::super::middleware::LaunchCtxPaths::Pending {
                cwd: Some(&repo_root),
                workspace: &workspace,
                worktree_config: &machine.agents.worktree,
                worktree_name: None,
            },
            facts: super::super::middleware::LaunchFactScope {
                runtime: &runtime,
                state: &state,
                workspace: &workspace,
                machine: &machine,
                room_accounts: &facts.room_accounts,
            },
            fact_memo: None,
            now,
            context_override: None,
            exclude_launch: None,
        },
    )
    .unwrap();
    let knobs = LaunchKnobs::default();

    let run_team = |team_spec: &str| {
        let request = SeatRequest::for_profile(team_spec);
        let outcome = resolve_layout_pass_with_chain(
            &LayoutPassRequest {
                seat: &request,
                knobs: &knobs,
                scope: ProfileScope::Agents,
                prompt: None,
                budget: None,
                lane: None,
                enforce_name_cardinality: false,
                embedded: EmbeddedAdmission::None,
                teams_scene: false,
                one_seat: false,
                single_agent_only: false,
                call: None,
                leader_default_mode: None,
                disallow_team: false,
                cohort_probe: None,
            },
            None,
            &machine,
            &effective,
            &facts,
            &chain,
            ctx_input.as_ref(),
        )
        .unwrap_or_else(|err| panic!("{team_spec} failed: {:#}", err.error));
        let LayoutPassOutcome::Ready(pass) = outcome else {
            panic!("{team_spec} unexpectedly held");
        };
        pass
    };

    let home_pass = run_team("home_duo");
    assert_eq!(home_pass.seats.len(), 2);
    let home_worker = &home_pass.seats[1].cell;
    assert_eq!(home_worker.kind.as_str(), "claude");
    assert_eq!(home_worker.launch.profile.as_deref(), Some("worker"));
    assert_eq!(home_worker.launch.model.as_deref(), Some("sonnet"));
    assert_eq!(home_worker.launch.effort.as_deref(), Some("low"));

    let repo_pass = run_team("repo_duo");
    assert_eq!(repo_pass.seats.len(), 2);
    let repo_worker = &repo_pass.seats[1].cell;
    assert_eq!(repo_worker.kind.as_str(), "codex");
    assert_eq!(repo_worker.launch.profile.as_deref(), Some("~worker"));
    assert_eq!(repo_worker.launch.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(repo_worker.launch.effort.as_deref(), Some("low"));
}

#[test]
fn one_seat_profile_rewrite_updates_qualified_spec_and_inferred_lane_in_both_directions() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path().join("repo");
    let config_home = dir.path().join("config-home");
    let cache_root = dir.path().join(".rimz-test");
    std::fs::create_dir_all(&repo_root).unwrap();
    std::fs::create_dir_all(config_home.join("agents")).unwrap();
    std::fs::create_dir_all(config_home.join("teams")).unwrap();
    std::fs::create_dir_all(config_home.join("middleware")).unwrap();

    std::fs::write(
        config_home.join("agents/claude_rev.md"),
        "---\ndescription: Reviewer\nharness: claude\n---\nReview.\n",
    )
    .unwrap();
    std::fs::write(
        config_home.join("teams/forge.md"),
        "---\ndescription: Forge\nstages: [Review]\nroles:\n  - role: reviewer\n    profile: claude_rev\n    owns: [Review]\nleader: reviewer\n---\nForge.\n",
    )
    .unwrap();
    std::fs::write(
        config_home.join("middleware/swap.js"),
        r#"
        export default function (req, _ctx, next) {
            if (req.profile === "forge.reviewer") {
                return next({ ...req, profile: "codex" });
            }
            if (req.profile === "codex") {
                return next({ ...req, profile: "reviewer" });
            }
            return next(req);
        }
        "#,
    )
    .unwrap();

    let workspace = crate::workspace::WorkspaceResolver::resolve(&repo_root, None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id.clone(), &cache_root).unwrap();
    let machine = MachineConfig::parse_text(
        &config_home.join("config.toml"),
        "[middleware]\nlaunch = [\"swap\"]\n",
        &config_home,
    )
    .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, &workspace.project_root, &config_home)
            .unwrap();
    let now = Timestamp::from_millisecond(1_700_000_000_000).unwrap();
    let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
    let chain = crate::harness::middleware::Chain::load(
        &config_home.join("middleware"),
        &machine.middleware.launch,
    )
    .unwrap();
    let origin = super::super::middleware::LaunchOriginContext::resolve(
        super::super::Starter::Human,
        None,
        None,
        None,
        false,
        false,
    );
    let ctx_input = super::super::middleware::build_launch_ctx_input(
        &chain,
        super::super::middleware::LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: super::super::middleware::LaunchCtxPaths::Pending {
                cwd: Some(&repo_root),
                workspace: &workspace,
                worktree_config: &machine.agents.worktree,
                worktree_name: None,
            },
            facts: super::super::middleware::LaunchFactScope {
                runtime: &runtime,
                state: &state,
                workspace: &workspace,
                machine: &machine,
                room_accounts: &facts.room_accounts,
            },
            fact_memo: None,
            now,
            context_override: None,
            exclude_launch: None,
        },
    )
    .unwrap();

    let lane: LaneName = "forge".parse().unwrap();
    let mut live_member = AgentState::stub("claude", "lead", AgentStatus::Running);
    live_member.lane = Some(
        crate::ids::Lane::own(crate::ids::LaneHome::Trunk, repo_root.to_string_lossy())
            .named(lane.clone()),
    );
    live_member.team = Some("forge".to_owned());
    let snapshot =
        crate::store::snapshot::SidebarSnapshot::build_with_agents(id, vec![live_member], now);
    let knobs = LaunchKnobs::default();
    let run_spec = |spec: &str| {
        let request = SeatRequest::for_profile(spec);
        let outcome = resolve_layout_pass_with_chain(
            &LayoutPassRequest {
                seat: &request,
                knobs: &knobs,
                scope: ProfileScope::Agents,
                prompt: None,
                budget: None,
                lane: Some(&lane),
                enforce_name_cardinality: false,
                embedded: EmbeddedAdmission::None,
                teams_scene: false,
                one_seat: false,
                single_agent_only: false,
                call: None,
                leader_default_mode: None,
                disallow_team: false,
                cohort_probe: None,
            },
            Some(&snapshot),
            &machine,
            &effective,
            &facts,
            &chain,
            ctx_input.as_ref(),
        )
        .unwrap_or_else(|err| panic!("{spec} failed: {:#}", err.error));
        let LayoutPassOutcome::Ready(pass) = outcome else {
            panic!("{spec} unexpectedly held");
        };
        pass
    };

    let to_standalone = run_spec("reviewer");
    assert_eq!(to_standalone.seats[0].cell.kind.as_str(), "codex");
    assert_eq!(to_standalone.team_name, None);
    assert_eq!(to_standalone.inferred_lane, None);
    assert_eq!(to_standalone.qualified_spec, None);

    let to_role = run_spec("codex");
    assert_eq!(to_role.seats[0].cell.kind.as_str(), "claude");
    assert_eq!(
        to_role.seats[0].cell.launch.role.as_deref(),
        Some("reviewer")
    );
    assert_eq!(to_role.team_name.as_deref(), Some("forge"));
    assert_eq!(to_role.inferred_lane, Some(lane));
    assert_eq!(to_role.qualified_spec.as_deref(), Some("forge.reviewer"));
}

#[test]
fn resolve_layout_pass_with_chain_writes_accepted_labels_and_exposes_prior_seat_labels() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path().join("repo");
    let config_home = dir.path().join("config-home");
    let cache_root = dir.path().join(".rimz-test");
    std::fs::create_dir_all(&repo_root).unwrap();
    std::fs::create_dir_all(config_home.join("agents")).unwrap();
    std::fs::create_dir_all(config_home.join("teams")).unwrap();
    std::fs::create_dir_all(config_home.join("middleware")).unwrap();

    std::fs::write(
        config_home.join("agents/worker.md"),
        "---\ndescription: Worker\nharness: claude\n---\nWork.\n",
    )
    .unwrap();
    std::fs::write(
        config_home.join("teams/duo.md"),
        "---\ndescription: Duo\nstages: [Plan, Build]\nroles:\n  - role: lead\n    profile: worker\n    owns: [Plan]\n  - role: helper\n    profile: worker\n    owns: [Build]\nleader: lead\nlayout: lead,helper\n---\nDuo.\n",
    )
    .unwrap();
    std::fs::write(
        config_home.join("middleware/tag.js"),
        r#"
        export default function (req, ctx, next) {
            let plan = next(req);
            if (ctx.seat.index === 0) {
                return label(label(plan, "heavy"), "seat:lead");
            }
            const priorLabels = ctx.launch.seats[0].plan.labels;
            if (JSON.stringify(priorLabels) !== JSON.stringify(["heavy", "seat:lead"])) {
                throw new Error("seat 1 missing prior seat labels: " + JSON.stringify(priorLabels));
            }
            return label(plan, "seat:helper");
        }
        "#,
    )
    .unwrap();

    let workspace = crate::workspace::WorkspaceResolver::resolve(&repo_root, None).unwrap();
    let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
    let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
    let state = StatePaths::under(id, &cache_root).unwrap();
    let machine = MachineConfig::parse_text(
        &config_home.join("config.toml"),
        "[middleware]\nlaunch = [\"tag\"]\n",
        &config_home,
    )
    .unwrap();
    let effective =
        crate::config::effective::load_with_roots(&machine, &workspace.project_root, &config_home)
            .unwrap();
    let now = Timestamp::from_millisecond(1_700_000_000_000).unwrap();
    let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
    let chain = crate::harness::middleware::Chain::load(
        &config_home.join("middleware"),
        &machine.middleware.launch,
    )
    .unwrap();
    let origin = super::super::middleware::LaunchOriginContext::resolve(
        super::super::Starter::Human,
        None,
        None,
        None,
        false,
        false,
    );
    let ctx_input = super::super::middleware::build_launch_ctx_input(
        &chain,
        super::super::middleware::LaunchCtxParams {
            origin: &origin,
            caller: None,
            paths: super::super::middleware::LaunchCtxPaths::Pending {
                cwd: Some(&repo_root),
                workspace: &workspace,
                worktree_config: &machine.agents.worktree,
                worktree_name: None,
            },
            facts: super::super::middleware::LaunchFactScope {
                runtime: &runtime,
                state: &state,
                workspace: &workspace,
                machine: &machine,
                room_accounts: &facts.room_accounts,
            },
            fact_memo: None,
            now,
            context_override: None,
            exclude_launch: None,
        },
    )
    .unwrap();
    let knobs = LaunchKnobs::default();
    let request = SeatRequest::for_profile("duo");
    let LayoutPassOutcome::Ready(pass) = resolve_layout_pass_with_chain(
        &LayoutPassRequest {
            seat: &request,
            knobs: &knobs,
            scope: ProfileScope::Agents,
            prompt: None,
            budget: None,
            lane: None,
            enforce_name_cardinality: false,
            embedded: EmbeddedAdmission::None,
            teams_scene: false,
            one_seat: false,
            single_agent_only: false,
            call: None,
            leader_default_mode: None,
            disallow_team: false,
            cohort_probe: None,
        },
        None,
        &machine,
        &effective,
        &facts,
        &chain,
        ctx_input.as_ref(),
    )
    .unwrap_or_else(|err| panic!("duo resolve failed: {:#}", err.error)) else {
        panic!("unexpected hold");
    };
    let expected_lead: std::collections::BTreeSet<String> = ["heavy", "seat:lead"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let expected_helper: std::collections::BTreeSet<String> =
        ["seat:helper"].into_iter().map(str::to_owned).collect();
    assert_eq!(pass.seats[0].cell.launch.labels, expected_lead);
    assert!(pass.seats[0].cell.launch.middleware.is_none());
    assert_eq!(pass.seats[1].cell.launch.labels, expected_helper);
    assert!(pass.seats[1].cell.launch.middleware.is_none());
    let layout_cells: Vec<_> = pass.layout.agent_cells().collect();
    assert_eq!(layout_cells[0].launch.labels, expected_lead);
    assert_eq!(layout_cells[1].launch.labels, expected_helper);
}

#[test]
fn resolve_layout_pass_with_chain_counts_earlier_accepted_seats_via_ctx_count() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path().join("repo");
    let config_home = dir.path().join("config-home");
    let cache_root = dir.path().join(".rimz-test");
    std::fs::create_dir_all(&repo_root).unwrap();
    std::fs::create_dir_all(config_home.join("agents")).unwrap();
    std::fs::create_dir_all(config_home.join("teams")).unwrap();
    std::fs::create_dir_all(config_home.join("middleware")).unwrap();

    std::fs::write(
        config_home.join("agents/worker.md"),
        "---\ndescription: Worker\nharness: claude\n---\nWork.\n",
    )
    .unwrap();
    std::fs::write(
        config_home.join("teams/duo.md"),
        "---\ndescription: Duo\nstages: [Plan, Build]\nroles:\n  - role: lead\n    profile: worker\n    owns: [Plan]\n  - role: helper\n    profile: worker\n    owns: [Build]\nleader: lead\nlayout: lead,helper\n---\nDuo.\n",
    )
    .unwrap();
    std::fs::write(
        config_home.join("middleware/count_seats.js"),
        r#"
        export default function (req, ctx, next) {
            if (ctx.seat.index === 0) {
                if (ctx.count("heavy") !== 0) {
                    throw new Error("seat 0 expected heavy=0, got " + ctx.count("heavy"));
                }
                attempt(() => label(next({ ...req, model: "sonnet" }), "dropped"));
                return label(next(req), "heavy");
            }
            if (ctx.count("heavy") !== 1) {
                throw new Error("seat 1 expected heavy=1, got " + ctx.count("heavy"));
            }
            if (ctx.count("dropped") !== 0) {
                throw new Error("seat 1 must not count dropped attempt label, got " + ctx.count("dropped"));
            }
            return label(next(req), "heavy");
        }
        "#,
    )
    .unwrap();

    let mut frame_env = crate::utils::env::snapshot();
    frame_env.insert("HOME".to_owned(), dir.path().to_string_lossy().into_owned());
    frame_env.insert(
        "RIMZ_HOME".to_owned(),
        config_home.to_string_lossy().into_owned(),
    );
    frame_env.insert(
        "XDG_STATE_HOME".to_owned(),
        dir.path().join("xdg-state").to_string_lossy().into_owned(),
    );
    frame_env.insert(
        "XDG_CACHE_HOME".to_owned(),
        dir.path().join("xdg-cache").to_string_lossy().into_owned(),
    );
    crate::utils::env::with_frame(frame_env, repo_root.clone(), || {
        let workspace = crate::workspace::WorkspaceResolver::resolve(&repo_root, None).unwrap();
        let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
        let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
        let state = StatePaths::under(id, &cache_root).unwrap();
        let machine = MachineConfig::parse_text(
            &config_home.join("config.toml"),
            "[middleware]\nlaunch = [\"count_seats\"]\n",
            &config_home,
        )
        .unwrap();
        let effective = crate::config::effective::load_with_roots(
            &machine,
            &workspace.project_root,
            &config_home,
        )
        .unwrap();
        let now = Timestamp::from_millisecond(1_700_000_000_000).unwrap();
        let facts = ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
        let chain = crate::harness::middleware::Chain::load(
            &config_home.join("middleware"),
            &machine.middleware.launch,
        )
        .unwrap();
        let origin = super::super::middleware::LaunchOriginContext::resolve(
            super::super::Starter::Human,
            None,
            None,
            None,
            false,
            false,
        );
        let ctx_input = super::super::middleware::build_launch_ctx_input(
            &chain,
            super::super::middleware::LaunchCtxParams {
                origin: &origin,
                caller: None,
                paths: super::super::middleware::LaunchCtxPaths::Pending {
                    cwd: Some(&repo_root),
                    workspace: &workspace,
                    worktree_config: &machine.agents.worktree,
                    worktree_name: None,
                },
                facts: super::super::middleware::LaunchFactScope {
                    runtime: &runtime,
                    state: &state,
                    workspace: &workspace,
                    machine: &machine,
                    room_accounts: &facts.room_accounts,
                },
                fact_memo: None,
                now,
                context_override: None,
                exclude_launch: None,
            },
        )
        .unwrap();
        let knobs = LaunchKnobs::default();
        let request = SeatRequest::for_profile("duo");
        let LayoutPassOutcome::Ready(pass) = resolve_layout_pass_with_chain(
            &LayoutPassRequest {
                seat: &request,
                knobs: &knobs,
                scope: ProfileScope::Agents,
                prompt: None,
                budget: None,
                lane: None,
                enforce_name_cardinality: false,
                embedded: EmbeddedAdmission::None,
                teams_scene: false,
                one_seat: false,
                single_agent_only: false,
                call: None,
                leader_default_mode: None,
                disallow_team: false,
                cohort_probe: None,
            },
            None,
            &machine,
            &effective,
            &facts,
            &chain,
            ctx_input.as_ref(),
        )
        .unwrap_or_else(|err| panic!("duo count resolve failed: {:#}", err.error)) else {
            panic!("unexpected hold");
        };
        let expected: std::collections::BTreeSet<String> =
            ["heavy"].into_iter().map(str::to_owned).collect();
        assert_eq!(pass.seats[0].cell.launch.labels, expected);
        assert_eq!(pass.seats[1].cell.launch.labels, expected);
        assert_eq!(
            pass.traces[0].trace.facts,
            vec![crate::harness::middleware::FactKey::Count {
                key: "heavy".to_owned(),
                per: None,
            }]
        );
        assert_eq!(
            pass.traces[1].trace.facts,
            vec![
                crate::harness::middleware::FactKey::Count {
                    key: "heavy".to_owned(),
                    per: None,
                },
                crate::harness::middleware::FactKey::Count {
                    key: "dropped".to_owned(),
                    per: None,
                },
            ]
        );
    });
}

#[test]
fn resolve_layout_pass_with_chain_enforces_limit_across_seats_and_exposes_plan_limits() {
    let dir = tempfile::tempdir().unwrap();
    let repo_root = dir.path().join("repo");
    let config_home = dir.path().join("config-home");
    let cache_root = dir.path().join(".rimz-test");
    std::fs::create_dir_all(&repo_root).unwrap();
    std::fs::create_dir_all(config_home.join("agents")).unwrap();
    std::fs::create_dir_all(config_home.join("teams")).unwrap();
    std::fs::create_dir_all(config_home.join("middleware")).unwrap();

    std::fs::write(
        config_home.join("agents/worker.md"),
        "---\ndescription: Worker\nharness: claude\n---\nWork.\n",
    )
    .unwrap();
    std::fs::write(
        config_home.join("teams/duo.md"),
        "---\ndescription: Duo\nstages: [Plan, Build]\nroles:\n  - role: lead\n    profile: worker\n    owns: [Plan]\n  - role: helper\n    profile: worker\n    owns: [Build]\nleader: lead\nlayout: lead,helper\n---\nDuo.\n",
    )
    .unwrap();
    std::fs::write(
        config_home.join("middleware/limit_two.js"),
        r#"
        export default function (req, ctx, next) {
            if (ctx.seat.index === 1) {
                const prior = ctx.launch.seats[0].plan;
                if (!prior || JSON.stringify(prior.limits) !== JSON.stringify([{ key: "heavy", max: 2 }])) {
                    throw new Error("expected seat 0 plan.limits, got " + JSON.stringify(prior && prior.limits));
                }
            }
            return limit(next(req), "heavy", 2);
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        config_home.join("middleware/limit_one.js"),
        r#"
        export default function (req, _ctx, next) {
            return limit(next(req), "heavy", 1);
        }
        "#,
    )
    .unwrap();

    let mut frame_env = crate::utils::env::snapshot();
    frame_env.insert("HOME".to_owned(), dir.path().to_string_lossy().into_owned());
    frame_env.insert(
        "RIMZ_HOME".to_owned(),
        config_home.to_string_lossy().into_owned(),
    );
    frame_env.insert(
        "XDG_STATE_HOME".to_owned(),
        dir.path().join("xdg-state").to_string_lossy().into_owned(),
    );
    frame_env.insert(
        "XDG_CACHE_HOME".to_owned(),
        dir.path().join("xdg-cache").to_string_lossy().into_owned(),
    );
    crate::utils::env::with_frame(frame_env, repo_root.clone(), || {
        let workspace = crate::workspace::WorkspaceResolver::resolve(&repo_root, None).unwrap();
        let id = crate::WorkspaceId::from_project_root(&workspace.project_root);
        let runtime = RuntimePaths::under(id.clone(), &cache_root).unwrap();
        let state = StatePaths::under(id, &cache_root).unwrap();
        let now = Timestamp::from_millisecond(1_700_000_000_000).unwrap();
        let origin = super::super::middleware::LaunchOriginContext::resolve(
            super::super::Starter::Human,
            None,
            None,
            None,
            false,
            false,
        );
        let knobs = LaunchKnobs::default();
        let request = SeatRequest::for_profile("duo");
        let pass_request = LayoutPassRequest {
            seat: &request,
            knobs: &knobs,
            scope: ProfileScope::Agents,
            prompt: None,
            budget: None,
            lane: None,
            enforce_name_cardinality: false,
            embedded: EmbeddedAdmission::None,
            teams_scene: false,
            one_seat: false,
            single_agent_only: false,
            call: None,
            leader_default_mode: None,
            disallow_team: false,
            cohort_probe: None,
        };

        let run_with_stem = |stem: &str| {
            let machine = MachineConfig::parse_text(
                &config_home.join("config.toml"),
                &format!("[middleware]\nlaunch = [\"{stem}\"]\n"),
                &config_home,
            )
            .unwrap();
            let effective = crate::config::effective::load_with_roots(
                &machine,
                &workspace.project_root,
                &config_home,
            )
            .unwrap();
            let facts =
                ResolveFacts::read(&runtime, &state, &workspace.project_root, &machine, now);
            let chain = crate::harness::middleware::Chain::load(
                &config_home.join("middleware"),
                &machine.middleware.launch,
            )
            .unwrap();
            let ctx_input = super::super::middleware::build_launch_ctx_input(
                &chain,
                super::super::middleware::LaunchCtxParams {
                    origin: &origin,
                    caller: None,
                    paths: super::super::middleware::LaunchCtxPaths::Pending {
                        cwd: Some(&repo_root),
                        workspace: &workspace,
                        worktree_config: &machine.agents.worktree,
                        worktree_name: None,
                    },
                    facts: super::super::middleware::LaunchFactScope {
                        runtime: &runtime,
                        state: &state,
                        workspace: &workspace,
                        machine: &machine,
                        room_accounts: &facts.room_accounts,
                    },
                    fact_memo: None,
                    now,
                    context_override: None,
                    exclude_launch: None,
                },
            )
            .unwrap();
            resolve_layout_pass_with_chain(
                &pass_request,
                None,
                &machine,
                &effective,
                &facts,
                &chain,
                ctx_input.as_ref(),
            )
        };

        let LayoutPassOutcome::Ready(pass) = run_with_stem("limit_two")
            .unwrap_or_else(|err| panic!("duo limit_two failed: {:#}", err.error))
        else {
            panic!("unexpected hold for limit_two");
        };
        let expected_labels: std::collections::BTreeSet<String> =
            ["heavy"].into_iter().map(str::to_owned).collect();
        assert_eq!(pass.seats[0].cell.launch.labels, expected_labels);
        assert_eq!(pass.seats[1].cell.launch.labels, expected_labels);

        let err = match run_with_stem("limit_one") {
            Err(err) => err,
            Ok(_) => panic!("duo limit_one must reject on seat 1"),
        };
        let mw_err = err
            .error
            .source
            .downcast_ref::<super::super::middleware::MiddlewareError>()
            .expect("expected MiddlewareError::Reject");
        assert!(
            matches!(
                mw_err,
                super::super::middleware::MiddlewareError::Reject { reason, fixes, .. }
                    if reason.contains("at most 1")
                        && reason.contains("at least 2")
                        && fixes.iter().any(|fix| fix.contains("limit_one.js") && fix.contains("heavy"))
            ),
            "unexpected reject error: {mw_err:?}"
        );
    });
}
