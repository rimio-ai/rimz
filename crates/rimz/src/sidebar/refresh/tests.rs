use super::*;
use crate::WorkspaceId;
use crate::agents::{AgentState, AgentStatus};
use jiff::Timestamp;

#[test]
fn codex_origin_overrides_read_transcript_and_worktree_from_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("rollout.jsonl");
    let worktree = dir.path().join("repo");
    let now = Timestamp::now();
    let agent = AgentState {
        status: AgentStatus::Running,
        worktree_path: Some(worktree.display().to_string()),
        transcript_path: Some(transcript.display().to_string()),
        ..crate::testkit::agent_state("codex", "codex-1", now)
    };
    let snapshot = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(&worktree),
        vec![agent],
        now,
    );

    let overrides = transcript_origin_overrides(&snapshot);

    assert_eq!(overrides.get(&transcript), Some(&worktree));
}

#[test]
fn origin_overrides_pin_every_adapter() {
    let _plugins = crate::agents::registry::overlay_standard_test_plugins();
    let kinds: Vec<&'static str> = crate::agents::all_definitions()
        .map(|definition| definition.spec().kind)
        .collect();
    assert!(kinds.contains(&"testbot"));

    let dir = tempfile::tempdir().unwrap();
    let now = Timestamp::now();
    for kind in kinds {
        let transcript = dir.path().join(format!("{kind}-rollout.jsonl"));
        let worktree = dir.path().join(format!("{kind}-repo"));

        let agent = AgentState {
            status: AgentStatus::Running,
            worktree_path: Some(worktree.display().to_string()),
            transcript_path: Some(transcript.display().to_string()),
            ..crate::testkit::agent_state(kind, &format!("{kind}-1"), now)
        };
        let snapshot = SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(&worktree),
            vec![agent],
            now,
        );
        let overrides = transcript_origin_overrides(&snapshot);
        if kind == "codex" {
            assert_eq!(overrides.len(), 1, "{kind}");
            assert_eq!(overrides.get(&transcript), Some(&worktree), "{kind}");
        } else {
            assert!(overrides.is_empty(), "{kind}: {overrides:?}");
        }

        let pane = crate::pane::PaneRef::from_id(crate::ids::PaneId::from_parts(
            crate::MuxName::Tmux,
            "%1",
        ));
        let fallback_agent = AgentState {
            status: AgentStatus::Running,
            pane: Some(pane.clone()),
            worktree_path: Some(worktree.display().to_string()),
            transcript_path: Some(transcript.display().to_string()),
            ..crate::testkit::agent_state(kind, &format!("{kind}-2"), now)
        };
        let mut fallback_snapshot = SidebarSnapshot::build_with_agents(
            WorkspaceId::from_project_root(&worktree),
            vec![fallback_agent],
            now,
        )
        .with_live_panes(vec![crate::pane::PaneRef {
            command: Some(kind.to_owned()),
            cwd: Some(worktree.display().to_string()),
            ..pane
        }]);
        assert!(
            fallback_snapshot.rows().next().is_some(),
            "{kind} fallback row must exist"
        );
        std::sync::Arc::make_mut(&mut fallback_snapshot.agents)[0].worktree_path = None;
        let fallback_overrides = transcript_origin_overrides(&fallback_snapshot);
        if kind == "codex" {
            assert_eq!(
                fallback_overrides.get(&transcript),
                Some(&worktree),
                "{kind} fallback"
            );
        } else {
            assert!(
                fallback_overrides.is_empty(),
                "{kind} fallback: {fallback_overrides:?}"
            );
        }
    }
}

fn runtime_root() -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    (dir, runtime)
}

fn publish(runtime: &RuntimePaths, scope_hash: &str, usd: f64) {
    let mut cache = WorkspaceSpendingCache {
        scope_hash: scope_hash.to_owned(),
        ..WorkspaceSpendingCache::default()
    };
    cache.tally.year.usd = usd;
    crate::agents::spending::write_workspace_spending_cache(
        &runtime.workspace_spending_path(scope_hash),
        &cache,
    );
}

#[test]
fn scope_hash_miss_serves_the_sole_published_tally() {
    let (_dir, runtime) = runtime_root();
    publish(&runtime, &"a".repeat(64), 12.5);

    let served = matching_workspace_cache(&runtime, &"b".repeat(64));

    assert_eq!(
        served.tally.year.usd, 12.5,
        "a reader whose roots lag the producer reads the published tally, not an empty room"
    );
}

#[test]
fn scope_hash_hit_prefers_its_own_sidecar() {
    let (_dir, runtime) = runtime_root();
    let mine = "c".repeat(64);
    publish(&runtime, &mine, 3.0);
    publish(&runtime, &"d".repeat(64), 99.0);

    let served = matching_workspace_cache(&runtime, &mine);

    assert_eq!(served.tally.year.usd, 3.0);
}

#[test]
fn ambiguous_publications_stay_unknown() {
    let (_dir, runtime) = runtime_root();
    publish(&runtime, &"e".repeat(64), 7.0);
    publish(&runtime, &"f".repeat(64), 9.0);

    let served = matching_workspace_cache(&runtime, &"0".repeat(64));

    assert!(
        served.tally.is_zero(),
        "two candidates name no single producer publication to trust"
    );
}

#[test]
fn no_publication_stays_unknown() {
    let (_dir, runtime) = runtime_root();

    let served = matching_workspace_cache(&runtime, &"a".repeat(64));

    assert!(served.tally.is_zero());
}

#[test]
fn orphan_sweep_scan_is_ttl_gated() {
    assert!(orphan_sweep_due(None, 1_000));
    assert!(!orphan_sweep_due(Some(1_000), 1_001));
    assert!(orphan_sweep_due(
        Some(1_000),
        1_000 + ORPHAN_SWEEP_SCAN_TTL.as_millis() as u64
    ));
}

#[test]
fn heavy_lanes_load_seat_policy_for_bare_harness_seat() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    write_def(
        &home,
        "agents/codex.md",
        "---\ndescription: Codex base\nsmart-compact: 60k\ntools: [Read]\n---\nCodex house.\n",
    );
    let mut config = MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap();
    config.harness.smart_compact = None;
    let bare = running_seat("codex", "codex-bare", None, None, None, 62_000);
    let mut room = SeatPolicyRoom::new(None, vec![bare.clone()]);
    room.pass(&Arc::new(config));
    let claim = crate::harness::soft_compact::claim_pending(
        &room.runtime,
        &bare.kind,
        None,
        Some(bare.agent_id.as_str()),
    )
    .expect("bare harness seat must arm smart-compaction reminder from its harness base");
    assert_eq!(claim.agent_id, bare.agent_id);
    assert_eq!(claim.rung, 1);
    assert_eq!(
        claim.threshold,
        crate::store::message::AutoCompact::Tokens(60_000)
    );
}

#[test]
fn refresh_state_reuses_pass_steps_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let config = Arc::new(MachineConfig::parse_text(&home.join("config.toml"), "", &home).unwrap());
    let mut room = SeatPolicyRoom::new(None, Vec::new());

    room.pass(&config);
    let pass_len = room.state.pass_steps().len();
    let pass_capacity = room.state.pass_steps().capacity();
    assert!(pass_len > 0);

    while room.state.pass_steps().capacity() == pass_capacity {
        room.state.pass_steps.step("sentinel", || ());
    }
    let grown_capacity = room.state.pass_steps().capacity();

    room.pass(&config);
    assert_eq!(
        room.state.pass_steps().len(),
        pass_len,
        "a pass starts from a cleared recorder"
    );
    assert_eq!(
        room.state.pass_steps().capacity(),
        grown_capacity,
        "a pass refills the retained buffer"
    );
}

#[test]
fn only_a_host_pass_starts_the_middleware_data_refresher() {
    with_isolated_rimz_home(
        "only_a_host_pass_starts_the_middleware_data_refresher",
        "RIMZ_TEST_MIDDLEWARE_DATA_PASS_CHILD",
        |home| {
            let config = Arc::new(
                MachineConfig::parse_text(
                    &home.join("config.toml"),
                    "[middleware.data.probe]\ncommand = [\"probe\"]\n",
                    home,
                )
                .unwrap(),
            );
            let started = |pass| {
                crate::child_process::DETACHED_RIMZ_LABELS.take();
                SeatPolicyRoom::new(None, Vec::new()).pass_as(&config, pass);
                crate::child_process::DETACHED_RIMZ_LABELS
                    .take()
                    .into_iter()
                    .filter(|label| *label == "middleware-data")
                    .count()
            };
            assert_eq!(
                (started(RefreshPass::OneShot), started(RefreshPass::Host)),
                (0, 1)
            );
        },
    );
}

#[test]
fn only_a_host_pass_runs_auto_continue_and_auto_redeem() {
    with_isolated_rimz_home(
        "only_a_host_pass_runs_auto_continue_and_auto_redeem",
        "RIMZ_TEST_AUTO_ACTIONS_PASS_CHILD",
        |home| {
            let config = Arc::new(
                MachineConfig::parse_text(
                    &home.join("config.toml"),
                    "[resume]\nauto_continue = true\n[accounts.codex.spare]\nhome = \"/srv/spare\"\n",
                    home,
                )
                .unwrap(),
            );
            let started = |pass| {
                let error_at = Timestamp::now() - jiff::SignedDuration::from_secs(600);
                let mut parked = crate::testkit::agent_state("claude", "sess", error_at);
                parked.status = AgentStatus::Failed;
                parked.turn_started_at = Some(error_at);
                parked.last_activity = error_at;
                let mut context = crate::agents::AgentContext::new("claude", error_at);
                context.turn_error = Some(crate::agents::AgentTurnError {
                    model: None,
                    ended_turn: false,
                    class: crate::agents::TurnErrorClass::PausedOverloaded,
                    at: error_at,
                    label: Some("overloaded".to_owned()),
                    refill_at: None,
                });
                parked.context = Some(context);
                let mut room = SeatPolicyRoom::new(None, vec![parked]);
                let expiry = room.snapshot.now + jiff::SignedDuration::from_secs(10 * 60);
                let codex_key: crate::ids::LoginKey = "codex@spare".parse().unwrap();
                let mut credits = crate::agents::credits::CreditsCache::default();
                credits.logins.insert(
                    codex_key,
                    crate::agents::credits::ProviderCreditsEntry {
                        observed_at_ms: unix_now_ms(),
                        ok: true,
                        reset_credits: Some(crate::agents::ResetCredits {
                            count: 1,
                            soonest_expiry: Some(expiry),
                            expiries: vec![expiry],
                            effect: crate::agents::RedeemEffect::RestartsWindow,
                            grants: Vec::new(),
                        }),
                        ..Default::default()
                    },
                );
                crate::disk::atomic::write_temp_then_rename_cache(
                    &room.runtime.shared_credits_path(),
                    &credits,
                )
                .unwrap();
                crate::child_process::DETACHED_RIMZ_LABELS.take();
                room.pass_as(&config, pass);
                let labels = crate::child_process::DETACHED_RIMZ_LABELS.take();
                (
                    labels
                        .iter()
                        .filter(|label| **label == "agent-auto-continue")
                        .count(),
                    labels
                        .iter()
                        .filter(|label| **label == "agent-auto-redeem")
                        .count(),
                )
            };
            assert_eq!(
                (started(RefreshPass::OneShot), started(RefreshPass::Host)),
                ((0, 0), (1, 1))
            );
        },
    );
}

fn with_isolated_rimz_home(test_name: &str, env_guard: &str, body: impl FnOnce(&Path)) {
    if std::env::var_os(env_guard).is_none() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("sidebar::refresh::tests::{test_name}"),
                "--nocapture",
            ])
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path())
            .env(env_guard, "1")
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
    let home = crate::disk::paths::rimz_home();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[harness]\nsmart_compact = \"off\"\n",
    )
    .unwrap();
    body(&home);
}

struct SeatPolicyRoom {
    _dir: tempfile::TempDir,
    state_paths: crate::StatePaths,
    runtime: RuntimePaths,
    snapshot: SidebarSnapshot,
    state: ProducerRefreshState,
}

impl SeatPolicyRoom {
    fn new(project_root: Option<PathBuf>, agents: Vec<AgentState>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace =
            WorkspaceId::from_project_root(project_root.as_deref().unwrap_or(dir.path()));
        let state_paths = crate::StatePaths::under(workspace.clone(), dir.path()).unwrap();
        let runtime = RuntimePaths::under(workspace.clone(), dir.path()).unwrap();
        state_paths.ensure_dirs().unwrap();
        runtime.ensure_dirs().unwrap();
        let mut snapshot =
            SidebarSnapshot::build_with_agents(workspace, agents.clone(), Timestamp::now());
        snapshot.project_root = project_root;
        for (idx, agent) in agents.iter().enumerate() {
            std::sync::Arc::make_mut(&mut snapshot.agent_panes).push(
                crate::store::snapshot::PaneAgent {
                    checkout: None,
                    root_lane: false,
                    lane: None,
                    kind: agent.kind.clone(),
                    kind_ordinal: None,
                    name: None,
                    name_explicit: false,
                    profile: agent.profile.clone(),
                    role: agent.role.clone(),
                    channel: None,
                    agent_id: Some(agent.agent_id.clone()),
                    pane_id: crate::ids::PaneId::from_parts(
                        crate::ids::MuxName::Tmux,
                        format!("%{}", idx + 1),
                    ),
                    pane_pid: None,
                    worktree_path: None,
                    worktree_branch: None,
                },
            );
        }
        Self {
            _dir: dir,
            state_paths,
            runtime,
            snapshot,
            state: ProducerRefreshState::default(),
        }
    }

    fn pass(&mut self, config: &Arc<MachineConfig>) -> u64 {
        self.pass_as(config, RefreshPass::OneShot)
    }

    fn pass_as(&mut self, config: &Arc<MachineConfig>, pass: RefreshPass) -> u64 {
        let counters = crate::testkit::host_pass::thread_counters();
        let before = counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad);
        refresh_heavy_lanes(
            &self.snapshot,
            &[],
            &self.state_paths,
            &self.runtime,
            config,
            crate::agents::spending::service::SpendingServiceStartup::OneShot,
            pass,
            &crate::diag::DiagSink::disabled(),
            &mut self.state,
        );
        counters.get(crate::testkit::host_pass::Counter::SeatPolicyLoad) - before
    }

    fn claim(&self, seat: &AgentState) -> Option<crate::store::message::AutoCompact> {
        crate::harness::soft_compact::claim_pending(
            &self.runtime,
            &seat.kind,
            None,
            Some(seat.agent_id.as_str()),
        )
        .map(|claim| claim.threshold)
    }

    fn clear_claims(&self) {
        let _ = std::fs::remove_dir_all(self.runtime.live_path("soft-compact"));
    }
}

fn tokens(n: u64) -> Option<crate::store::message::AutoCompact> {
    Some(crate::store::message::AutoCompact::Tokens(n))
}

fn running_seat(
    kind: &str,
    id: &str,
    profile: Option<&str>,
    team: Option<&str>,
    role: Option<&str>,
    tokens: u64,
) -> AgentState {
    let now = Timestamp::now();
    let mut seat = crate::testkit::agent_state(kind, id, now);
    seat.status = AgentStatus::Running;
    seat.turn_started_at = Some(now);
    seat.usage.set_tokens(tokens);
    seat.profile = profile.map(str::to_owned);
    seat.team = team.map(str::to_owned);
    seat.role = role.map(str::to_owned);
    seat.record = None;
    seat
}

fn write_def(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn codex_base(compact: &str) -> String {
    format!("---\ndescription: Codex base\nsmart-compact: {compact}\ntools: [Read]\n---\nBase.\n")
}

fn crew_team(label: &str, compact: &str) -> String {
    format!(
        "---\ndescription: {label}\nleader: lead\nstages: [Plan]\nroles:\n  - role: lead\n    profile: reviewer\n    smart-compact: {compact}\n    owns: [Plan]\n---\n{label}.\n"
    )
}

fn crew_seat(id: &str, profile: Option<&str>, tokens: u64) -> AgentState {
    running_seat("claude", id, profile, Some("crew"), Some("lead"), tokens)
}

#[test]
fn heavy_lanes_reuse_seat_policy_across_unchanged_passes() {
    with_isolated_rimz_home(
        "heavy_lanes_reuse_seat_policy_across_unchanged_passes",
        "RIMZ_TEST_SEAT_POLICY_REUSE_HOME",
        |home| {
            write_def(home, "agents/codex.md", &codex_base("60k"));
            let seat = running_seat("codex", "codex-1", None, None, None, 65_000);
            let mut room = SeatPolicyRoom::new(None, vec![seat.clone()]);
            let config = MachineConfig::load_lenient();

            assert_eq!(room.pass(&config), 1);
            assert_eq!(room.claim(&seat), tokens(60_000));
            room.clear_claims();
            assert_eq!(room.pass(&config), 0);
            assert_eq!(room.claim(&seat), tokens(60_000));
        },
    );
}

#[test]
fn heavy_lanes_reload_seat_policy_when_machine_config_changes() {
    with_isolated_rimz_home(
        "heavy_lanes_reload_seat_policy_when_machine_config_changes",
        "RIMZ_TEST_SEAT_POLICY_MACHINE_EDIT_HOME",
        |home| {
            write_def(home, "agents/codex.md", &codex_base("60k"));
            let seat = running_seat("codex", "codex-1", None, None, None, 130_000);
            let mut room = SeatPolicyRoom::new(None, vec![seat.clone()]);
            let first = MachineConfig::load_lenient();

            assert_eq!(room.pass(&first), 1);
            assert_eq!(room.claim(&seat), tokens(60_000));
            assert_eq!(room.pass(&first), 0);
            room.clear_claims();

            write_def(home, "agents/codex.md", &codex_base("120k"));
            crate::config::forget_loop_memos();
            let second = MachineConfig::load_lenient();
            assert!(!Arc::ptr_eq(&first, &second));

            assert_eq!(room.pass(&second), 1);
            assert_eq!(room.claim(&seat), tokens(120_000));
            assert_eq!(room.pass(&second), 0);
        },
    );
}

#[test]
fn heavy_lanes_drop_and_restore_repo_seat_policy_across_edit_and_regrant() {
    with_isolated_rimz_home(
        "heavy_lanes_drop_and_restore_repo_seat_policy_across_edit_and_regrant",
        "RIMZ_TEST_SEAT_POLICY_TRUST_HOME",
        |home| {
            let reviewer = "---\ndescription: Reviewer\nharness: claude\n---\nReviewer.\n";
            write_def(home, "agents/reviewer.md", reviewer);
            write_def(home, "teams/crew.md", &crew_team("Home crew", "60k"));
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().join("project");
            write_def(&project, ".rimz/agents/reviewer.md", reviewer);
            write_def(
                &project,
                ".rimz/teams/crew.md",
                &crew_team("Repo crew", "120k"),
            );
            let reviewer_id = crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "reviewer");
            let crew_id = crate::trust::ItemId::new(crate::trust::ItemKind::Team, "crew");
            crate::trust::grant_item(&project, &reviewer_id).unwrap();
            crate::trust::grant_item(&project, &crew_id).unwrap();

            let home_seat = crew_seat("claude-home", Some("crew.lead"), 150_000);
            let repo_seat = crew_seat("claude-repo", Some("~crew.lead"), 150_000);
            let mut room = SeatPolicyRoom::new(
                Some(project.clone()),
                vec![home_seat.clone(), repo_seat.clone()],
            );
            let config = MachineConfig::load_lenient();

            assert_eq!(room.pass(&config), 1);
            assert_eq!(room.claim(&home_seat), tokens(60_000));
            assert_eq!(room.claim(&repo_seat), tokens(120_000));
            assert_eq!(room.pass(&config), 0);
            room.clear_claims();

            write_def(
                &project,
                ".rimz/teams/crew.md",
                &crew_team("Repo crew edited", "90k"),
            );
            assert_eq!(room.pass(&config), 1);
            assert_eq!(room.claim(&home_seat), tokens(60_000));
            assert_eq!(room.claim(&repo_seat), None);
            assert_eq!(room.pass(&config), 0);
            room.clear_claims();

            crate::trust::grant_item(&project, &crew_id).unwrap();
            assert_eq!(room.pass(&config), 1);
            assert_eq!(room.claim(&repo_seat), tokens(90_000));
            assert_eq!(room.pass(&config), 0);
            room.clear_claims();

            crate::trust::revoke_item(&project, &crew_id).unwrap();
            assert_eq!(room.pass(&config), 1);
            assert_eq!(room.claim(&home_seat), tokens(60_000));
            assert_eq!(room.claim(&repo_seat), None);
            assert_eq!(room.pass(&config), 0);
        },
    );
}

#[test]
fn heavy_lanes_invalidate_seat_policy_on_non_executable_repo_config_edit() {
    with_isolated_rimz_home(
        "heavy_lanes_invalidate_seat_policy_on_non_executable_repo_config_edit",
        "RIMZ_TEST_SEAT_POLICY_REPO_TOML_HOME",
        |home| {
            write_def(
                home,
                "agents/reviewer.md",
                "---\ndescription: Home reviewer\nharness: claude\n---\nHome.\n",
            );
            write_def(
                home,
                "teams/crew.md",
                "---\ndescription: Home crew\nleader: lead\nkeep-warm: 2h\nstages: [Plan]\nroles:\n  - role: lead\n    profile: reviewer\n    owns: [Plan]\n---\nHome crew.\n",
            );
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().join("project");
            let initial_toml = "[tasks.check]\nkind = \"shell\"\nargs = [\"true\"]\ntimeout = \"5m\"\ncron = \"0 * * * *\"\n";
            write_def(&project, ".rimz/config.toml", initial_toml);
            let check_id = crate::trust::ItemId::new(crate::trust::ItemKind::Task, "check");
            let granted = crate::trust::grant_item(&project, &check_id).unwrap();

            let seat = crew_seat("claude-team", None, 10_000);
            let mut room = SeatPolicyRoom::new(Some(project.clone()), vec![seat.clone()]);
            let config = MachineConfig::load_lenient();
            let key = keep_warm::horizon_key(&seat);
            let read_horizon = |runtime: &RuntimePaths| {
                keep_warm::read_keep_warm_cache(&runtime.keep_warm_path())
                    .horizons
                    .get(&key)
                    .copied()
            };

            assert_eq!(room.pass(&config), 1);
            assert_eq!(read_horizon(&room.runtime), Some(7200));
            assert_eq!(room.pass(&config), 0);

            write_def(
                &project,
                ".rimz/config.toml",
                &format!("{initial_toml}\n[agents.teams.crew]\nlayout = \"claude\"\n"),
            );
            let after = crate::trust::status(&project).unwrap();
            let after_task = after.items.iter().find(|item| item.id == check_id).unwrap();
            let granted_task = granted
                .items
                .iter()
                .find(|item| item.id == check_id)
                .unwrap();
            assert_eq!(after_task.state, crate::trust::ItemState::Granted);
            assert_eq!(after_task.current_digest, granted_task.current_digest);

            assert_eq!(room.pass(&config), 1);
            assert_eq!(read_horizon(&room.runtime), None);
        },
    );
}

#[test]
fn heavy_lanes_do_not_cache_seat_policy_when_trusted_repo_load_fails() {
    with_isolated_rimz_home(
        "heavy_lanes_do_not_cache_seat_policy_when_trusted_repo_load_fails",
        "RIMZ_TEST_SEAT_POLICY_LOAD_FAILURE_HOME",
        |home| {
            let reviewer = "---\ndescription: Reviewer\nharness: claude\n---\nReviewer.\n";
            write_def(home, "agents/reviewer.md", reviewer);
            write_def(home, "teams/crew.md", &crew_team("Home crew", "60k"));
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().join("project");
            write_def(&project, ".rimz/agents/reviewer.md", reviewer);
            write_def(
                &project,
                ".rimz/teams/crew.md",
                &crew_team("Repo crew", "120k"),
            );
            write_def(
                &project,
                ".rimz/config.toml",
                "[tasks.check]\nkind = \"shell\"\nargs = [\"true\"]\n",
            );
            let reviewer_id = crate::trust::ItemId::new(crate::trust::ItemKind::Agent, "reviewer");
            let crew_id = crate::trust::ItemId::new(crate::trust::ItemKind::Team, "crew");
            let task_id = crate::trust::ItemId::new(crate::trust::ItemKind::Task, "check");
            crate::trust::grant_item(&project, &reviewer_id).unwrap();
            crate::trust::grant_item(&project, &crew_id).unwrap();
            let granted = crate::trust::grant_item(&project, &task_id).unwrap();
            let task_record = std::fs::read_dir(&granted.record_dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("task-") && name.ends_with(".toml"))
                })
                .unwrap();
            std::fs::remove_file(&task_record).unwrap();
            std::fs::create_dir(&task_record).unwrap();

            let home_seat = crew_seat("claude-home", Some("crew.lead"), 150_000);
            let repo_seat = crew_seat("claude-repo", Some("~crew.lead"), 150_000);
            let mut room = SeatPolicyRoom::new(
                Some(project.clone()),
                vec![home_seat.clone(), repo_seat.clone()],
            );
            let config = MachineConfig::load_lenient();

            assert_eq!(room.pass(&config), 1);
            assert_eq!(room.claim(&home_seat), tokens(60_000));
            assert_eq!(room.claim(&repo_seat), None);
            room.clear_claims();

            assert_eq!(room.pass(&config), 1);
            assert_eq!(room.claim(&home_seat), tokens(60_000));
            assert_eq!(room.claim(&repo_seat), None);
            room.clear_claims();

            std::fs::remove_dir(&task_record).unwrap();
            crate::trust::grant_item(&project, &task_id).unwrap();

            assert_eq!(room.pass(&config), 1);
            assert_eq!(room.claim(&home_seat), tokens(60_000));
            assert_eq!(room.claim(&repo_seat), tokens(120_000));
            assert_eq!(room.pass(&config), 0);
        },
    );
}
