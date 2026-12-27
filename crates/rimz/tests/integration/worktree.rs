//! Integration coverage for `rimz worktree`.

#[cfg(unix)]
use std::io::Read;
use std::path::Path;
#[cfg(unix)]
use std::process::{Child, ExitStatus};
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};

use assert_cmd::assert::OutputAssertExt;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use rimz::EventEnvelope;
use rimz::agents::{AgentLifecycleObservation, LaunchParams, LifecycleSignal};
#[cfg(unix)]
use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};
#[cfg(unix)]
use rimz::ids::AgentKind;
use rimz::ids::AgentSessionId;
#[cfg(unix)]
use rimz::store::event::{AgentLaunchPayload, AgentLaunchState};
use rimz::store::message::{DeliveryGate, MessageRecord};
use serde_json::Value;

use crate::common::Env;
#[cfg(unix)]
use crate::common::exec_args;
use crate::common::git::{
    commit_file, configure_origin_rewrite, git, git_missing, git_stdout, git_succeeds, init_repo,
    publish_pr_ref, publish_pr_ref_without_branch,
};
#[cfg(unix)]
use crate::common::git::{configure_gitea_origin_rewrite, configure_github_origin_rewrite};
#[cfg(unix)]
use crate::common::{
    gh_fork_head, gh_same_repo_head, gt_fork_head, gt_same_repo_head, path_with_front,
    write_gh_pr_head_shim, write_gt_pr_head_shim,
};

#[cfg(unix)]
fn worktree_exec_request(worktree: &Path) -> ExecRequest {
    ExecRequest {
        result_file: None,
        isolation_default: None,
        kind: AgentKind::new_unchecked("codex"),
        action: ExecAction::Launch {
            prompt: None,
            extra_args: Vec::new(),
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
        worktree_path: Some(worktree.to_path_buf()),
        close_pane_on_exit: false,
        exit_on_run_completion: false,
        subagent: false,
        continue_session: false,
        no_continue: false,
        follow_up_message: None,
        reminder_section: None,
        identity: ExecIdentity::default(),
        rimz_capabilities: None,
        hibernate_wake: None,
        discarded_legacy_agent: None,
        degraded_to_bare: false,
    }
}

#[test]
fn stale_base_warning_is_stderr_only_and_uses_last_fetched_upstream() {
    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    env.record(&env.project_root);
    let origin = env.home_root.join("origin.git");
    git(repo, &["clone", "--bare", ".", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    for _ in 0..2 {
        git(repo, &["commit", "--allow-empty", "-m", "upstream"]);
    }
    git(repo, &["push", "-u", "origin", "main"]);
    env.rimz()
        .args(["worktree", "new", "current"])
        .assert()
        .success()
        .stderr(contains("behind").not());
    git(repo, &["reset", "--hard", "HEAD~2"]);
    env.rimz().args(["worktree", "new", "stale"]).assert().success()
        .stderr(contains("warning: base branch main is 2 commits behind origin/main as last fetched; fast-forward main first, or pass --base origin/main"))
        .stdout(contains("behind").not());
    git(repo, &["reset", "--hard", "origin/main~1"]);
    env.rimz()
        .args(["worktree", "new", "one-behind"])
        .assert()
        .success()
        .stderr(contains("1 commit behind origin/main"));
}

#[test]
fn unreadable_machine_config_refuses_worktree_creation() {
    let env = Env::new();
    init_repo(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    let config = env.rimz_home().join("config.toml");
    std::fs::write(
        &config,
        "[agents.worktree.hooks]\ncreated = touch HOOKRAN\n",
    )
    .unwrap();
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .code(1)
        .stderr(contains("cannot create a worktree"))
        .stderr(contains("TOML error"))
        .stderr(contains(config.display().to_string()))
        .stderr(contains("rimz: warning:").not());
    assert!(!env.home_root.join("project-worktrees/demo").exists());
    assert!(!git_stdout(&env.project_root, &["branch", "--list", "demo"]).contains("demo"));
    env.rimz()
        .args(["worktree", "list"])
        .assert()
        .success()
        .stderr(contains("warning:"))
        .stderr(contains("TOML error"))
        .stderr(contains(config.display().to_string()));
}

#[cfg(unix)]
#[test]
fn launch_creation_signals_once_and_reuse_is_silent() {
    use crate::common::{CommandTimeoutExt, write_failing_agent_shim, write_fake_login_shell};

    let env = Env::new();
    init_repo(&env.project_root);
    env.install_agent_hooks("claude");
    let shell = write_fake_login_shell(&env, "rimz-test-sh", &[]);
    let shim = write_failing_agent_shim(&env, "claude", 7);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    for attempt in 0..2 {
        // Launch transport may be unavailable; creation precedes it.
        let mut command = env.rimz();
        command.args(["agents", "claude", "-p", "test signal", "-w", "demo"]);
        if attempt == 1 {
            command.arg("--existing");
        }
        let output = command
            .env("SHELL", &shell)
            .env("PATH", crate::common::path_with_front(&shim))
            .bounded_output()
            .unwrap();
        assert!(
            env.home_root.join("project-worktrees/demo").exists(),
            "{output:?}"
        );
        let signals: Vec<Value> = env
            .read_events()
            .into_iter()
            .map(|event| serde_json::from_str::<Value>(event.params.get()).unwrap())
            .filter(|event| event["name"] == "worktree.created")
            .collect();
        assert_eq!(signals.len(), 1, "{output:?}");
        assert_eq!(signals[0]["payload"]["name"], "demo");
    }
}

#[test]
fn worktree_hooks_run_and_report_without_streaming_output() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(env.rimz_home().join("config.toml"), "[agents.worktree.hooks]\ncreated = 'echo captured; pwd > hook-cwd; echo \"$RIMZ_WORKTREE_PATH\" >> hook-cwd'\nremoved = 'echo removed > hook-removed'\n").unwrap();
    env.write_config(
        &env.project_root,
        "[agents.worktree.hooks]\ncreated = 'exit 9'\nremoved = 'exit 9'\n",
    );
    env.rimz()
        .args(["worktree", "new", "demo"])
        .env("RIMZ_WORKTREE_PATH", "/inherited/wrong")
        .assert()
        .success()
        .stdout(contains("  hook   : worktree.created ran"))
        .stdout(contains("captured").not());
    let path = env.home_root.join("project-worktrees/demo");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(path.join("hook-cwd")).unwrap(),
        format!("{}\n{}\n", path.display(), marker.worktree_path.display())
    );
    env.rimz()
        .args(["worktree", "remove", "demo", "--force"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(env.project_root.join("hook-removed")).unwrap(),
        "removed\n"
    );
    let signals: Vec<Value> = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "signal.emit")
        .map(|event| serde_json::from_str(event.params.get()).unwrap())
        .collect();
    assert_eq!(signals.len(), 2);
    for (event, name) in signals.iter().zip(["worktree.created", "worktree.removed"]) {
        assert_eq!(event["name"], name);
        assert_eq!(event["source"], "worktree");
        assert_eq!(event["payload"]["name"], "demo");
        assert_eq!(event["payload"]["branch"], "demo");
        assert_eq!(
            event["payload"]["path"],
            marker.worktree_path.to_str().unwrap()
        );
        assert_eq!(event["payload"]["repo"], marker.repo_root.to_str().unwrap());
    }
    assert!(signals[0]["payload"]["base"].is_string());
    assert_eq!(signals[1]["payload"]["branch_deleted"], true);
}

#[test]
fn worktree_created_and_removed_signals_use_normalized_paths_across_remove_and_sweep() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    for name in ["alpha", "beta"] {
        env.rimz()
            .args(["worktree", "new", name])
            .assert()
            .success();
    }

    let expected_alpha = env.home_root.join("project-worktrees/alpha");
    let expected_beta = env.home_root.join("project-worktrees/beta");
    let marker_alpha = rimz::worktree::read_marker_for_worktree(&expected_alpha)
        .unwrap()
        .unwrap();
    let marker_beta = rimz::worktree::read_marker_for_worktree(&expected_beta)
        .unwrap()
        .unwrap();
    assert_eq!(marker_alpha.worktree_path, expected_alpha);
    assert_eq!(marker_beta.worktree_path, expected_beta);

    env.rimz()
        .args(["worktree", "remove", "alpha"])
        .assert()
        .success();
    env.rimz().args(["worktree", "sweep"]).assert().success();

    let signals: Vec<Value> = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "signal.emit")
        .map(|event| serde_json::from_str(event.params.get()).unwrap())
        .collect();
    let path_for = |event_name: &str, tree_name: &str| {
        signals
            .iter()
            .find(|event| event["name"] == event_name && event["payload"]["name"] == tree_name)
            .and_then(|event| event["payload"]["path"].as_str())
            .map(str::to_owned)
    };
    let expected_alpha_str = expected_alpha.to_str().unwrap().to_owned();
    let expected_beta_str = expected_beta.to_str().unwrap().to_owned();
    assert_eq!(
        path_for("worktree.created", "alpha").as_deref(),
        Some(expected_alpha_str.as_str())
    );
    assert_eq!(
        path_for("worktree.removed", "alpha").as_deref(),
        Some(expected_alpha_str.as_str())
    );
    assert_eq!(
        path_for("worktree.created", "beta").as_deref(),
        Some(expected_beta_str.as_str())
    );
    assert_eq!(
        path_for("worktree.removed", "beta").as_deref(),
        Some(expected_beta_str.as_str())
    );
}

#[test]
fn failed_worktree_hook_reports_output_and_removes_tree_and_branch() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents.worktree.hooks]\ncreated = 'echo hook-out; echo hook-err >&2; exit 3'\n",
    )
    .unwrap();
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .failure()
        .stderr(contains("worktree.created"))
        .stderr(contains("hook-out"))
        .stderr(contains("hook-err"))
        .stderr(contains("tree removed"))
        .stderr(contains("agents.worktree.hooks.created"));
    assert!(!env.home_root.join("project-worktrees/demo").exists());
    assert!(!git_stdout(&env.project_root, &["branch", "--list", "demo"]).contains("demo"));
    assert!(
        env.read_events()
            .iter()
            .all(|event| event.method != "signal.emit")
    );
}

#[test]
fn worktree_reports_unknown_hook_keys() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents.worktree.hooks]\ncretaed = 'exit 3'\n",
    )
    .unwrap();
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success()
        .stderr(contains("agents.worktree.hooks.cretaed"));
}

#[test]
fn blank_worktree_hook_refuses_creation_before_side_effects() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    for event in ["created", "removed"] {
        std::fs::write(
            env.rimz_home().join("config.toml"),
            format!("[agents.worktree.hooks]\n{event} = '  '\n"),
        )
        .unwrap();
        env.rimz()
            .args(["worktree", "new", "demo"])
            .assert()
            .failure()
            .stderr(contains(format!("agents.worktree.hooks.{event}")));
        assert!(!env.home_root.join("project-worktrees/demo").exists());
        assert!(!git_stdout(&env.project_root, &["branch", "--list", "demo"]).contains("demo"));
    }
}

#[test]
fn worktree_new_list_and_remove_round_trip() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success()
        .stdout(contains("created demo"));

    let path = env.home_root.join("project-worktrees").join("demo");
    assert!(path.is_dir(), "worktree path exists");
    assert_eq!(
        git_stdout(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "demo"
    );
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert_eq!(
        marker.base_ref,
        git_stdout(&env.project_root, &["rev-parse", "HEAD"]),
        "marker stores the base commit snapshot"
    );
    assert_eq!(marker.base_branch.as_deref(), Some("main"));

    let out = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .output()
        .expect("spawn list");
    assert!(out.status.success(), "list succeeds");
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(parsed.as_array().expect("array").len(), 1);
    assert_eq!(
        parsed[0],
        serde_json::json!({
            "name": "demo",
            "path": path,
            "branch": "demo",
            "base_ref": marker.base_ref,
            "base_branch": "main",
            "from_pr": null,
            "dirty": false,
            "landed": true,
            "reasons": [],
            "holders": {
                "agents": [], "panes": 0, "loop_tasks": [],
                "teams": [], "workflow_runs": []
            },
            "external": null,
        })
    );

    commit_file(&path, "feature.txt", "feature\n", "feature");
    let out = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .output()
        .expect("spawn pending list");
    assert!(out.status.success(), "pending list succeeds");
    let pending: Value = serde_json::from_slice(&out.stdout).expect("pending json");
    assert_eq!(pending[0]["landed"], false);
    git(&env.project_root, &["merge", "--ff-only", "demo"]);

    env.rimz()
        .args(["worktree", "remove", "demo"])
        .assert()
        .success()
        .stdout(contains("removed demo"));
    assert!(!path.exists(), "worktree removed");
}

#[test]
fn unmanaged_launch_checkout_preserves_ownership_and_local_work() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let path = env.home_root.join("project-worktrees/feat-review");
    git_stdout(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-b",
            "feat/review",
            path.to_str().expect("path"),
        ],
    );
    std::fs::write(path.join("local.txt"), "keep me\n").expect("local work");
    let workspace = env.resolve_workspace(&env.project_root);
    let config = rimz::config::WorktreeConfig::default();
    assert!(matches!(
        rimz::worktree::resolve_launch_checkout(
            &workspace,
            &config,
            Some("feat/review"),
            None,
            rimz::worktree::LaunchBase::Configured
        ),
        Err(rimz::worktree::WorktreeErr::Unmarked { .. })
    ));
    let checkout =
        rimz::worktree::resolve_unmanaged_launch_checkout(&workspace, &config, "feat/review")
            .expect("resolve user-owned checkout");
    assert_eq!(
        checkout.cwd.canonicalize().expect("launch cwd"),
        path.canonicalize().expect("canonical checkout")
    );
    assert_eq!(checkout.worktree_name.as_deref(), Some("feat-review"));
    assert_eq!(checkout.generated_name(), None);
    assert!(!checkout.owns_checkout_lifecycle());
    #[cfg(unix)]
    {
        let alias = env.home_root.join("linked-worktrees");
        std::os::unix::fs::symlink(env.home_root.join("project-worktrees"), &alias)
            .expect("symlink worktree directory");
        let config = rimz::config::WorktreeConfig {
            dir: alias.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let checkout =
            rimz::worktree::resolve_unmanaged_launch_checkout(&workspace, &config, "feat-review")
                .expect("resolve through configured symlink");
        assert_eq!(checkout.cwd, alias.join("feat-review"));
    }
    assert_eq!(
        std::fs::read_to_string(path.join("local.txt")).expect("local work"),
        "keep me\n"
    );
    assert!(
        rimz::worktree::read_marker_for_worktree(&path)
            .expect("marker")
            .is_none()
    );
    assert!(
        rimz::worktree::discover_owned(&env.project_root)
            .expect("managed trees")
            .is_empty()
    );
    env.rimz()
        .args(["worktree", "remove", "feat-review", "--force"])
        .assert()
        .failure()
        .stderr(contains("not a RimZ-managed worktree"));
    assert!(path.exists());
}

#[test]
fn classify_named_reports_new_managed_unmanaged_and_probe_errors() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    let config = rimz::config::WorktreeConfig::default();

    assert!(matches!(
        rimz::worktree::classify_named(&env.project_root, &config, "feat-new"),
        Err(rimz::worktree::WorktreeErr::NotRepo)
    ));

    init_repo(&env.project_root);

    let new_path =
        rimz::worktree::worktree_path(&env.project_root, &config, "feat-new").expect("new path");
    assert_eq!(
        rimz::worktree::classify_named(&env.project_root, &config, "feat-new")
            .expect("classify new"),
        rimz::worktree::WorktreeClass::New
    );
    assert!(!new_path.exists());

    let managed = rimz::worktree::create(
        &env.project_root,
        &config,
        Some("feat-managed"),
        None,
        None,
        false,
        rimz::worktree::LaunchBase::Configured,
    )
    .expect("create managed worktree");
    assert_eq!(
        rimz::worktree::classify_named(&env.project_root, &config, "feat-managed")
            .expect("classify managed"),
        rimz::worktree::WorktreeClass::Managed
    );
    assert!(managed.marker.worktree_path.exists());

    let unmanaged_tree =
        rimz::worktree::worktree_path(&env.project_root, &config, "feat-unmanaged")
            .expect("unmanaged path");
    std::fs::create_dir_all(unmanaged_tree.parent().expect("parent")).expect("parent dir");
    git_stdout(
        &env.project_root,
        &[
            "worktree",
            "add",
            "-b",
            "feat-unmanaged",
            unmanaged_tree.to_str().expect("utf8 path"),
        ],
    );
    assert_eq!(
        rimz::worktree::classify_named(&env.project_root, &config, "feat-unmanaged")
            .expect("classify unmanaged linked tree"),
        rimz::worktree::WorktreeClass::Unmanaged
    );

    let plain_dir = rimz::worktree::worktree_path(&env.project_root, &config, "feat-plain")
        .expect("plain dir path");
    std::fs::create_dir_all(&plain_dir).expect("plain dir");
    let plain_result = rimz::worktree::classify_named(&env.project_root, &config, "feat-plain");
    assert!(
        matches!(
            plain_result,
            Err(rimz::worktree::WorktreeErr::NotLinkedWorktree { .. })
        ),
        "classify plain dir must refuse as NotLinkedWorktree, got: {plain_result:?}"
    );

    let foreign_repo = rimz::worktree::worktree_path(&env.project_root, &config, "feat-foreign")
        .expect("foreign repo path");
    std::fs::create_dir_all(&foreign_repo).expect("foreign repo dir");
    init_repo(&foreign_repo);
    let foreign_result = rimz::worktree::classify_named(&env.project_root, &config, "feat-foreign");
    assert!(
        matches!(
            foreign_result,
            Err(rimz::worktree::WorktreeErr::NotLinkedWorktree { .. })
        ),
        "classify foreign repo must refuse as NotLinkedWorktree, got: {foreign_result:?}"
    );

    assert_eq!(
        rimz::worktree::classify_named(&env.project_root, &config, "feat/nested")
            .expect("classify missing slash name"),
        rimz::worktree::WorktreeClass::New
    );
    rimz::worktree::create(
        &env.project_root,
        &config,
        Some("feat/nested"),
        None,
        None,
        false,
        rimz::worktree::LaunchBase::Configured,
    )
    .expect("create nested managed worktree");
    assert_eq!(
        rimz::worktree::classify_named(&env.project_root, &config, "feat/nested")
            .expect("classify managed slash name"),
        rimz::worktree::WorktreeClass::Managed
    );

    assert!(matches!(
        rimz::worktree::classify_named(&env.project_root, &config, "root"),
        Err(rimz::worktree::WorktreeErr::TrunkName)
    ));
    assert!(matches!(
        rimz::worktree::classify_named(&env.project_root, &config, "#feat"),
        Err(rimz::worktree::WorktreeErr::InvalidName(_))
    ));
}

#[test]
fn unmanaged_launch_checkout_rejects_non_worktrees_and_other_repositories() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let outside = env.home_root.join("project-worktrees/plain");
    std::fs::create_dir_all(&outside).expect("plain sibling directory");
    assert!(matches!(
        rimz::worktree::resolve_unmanaged_launch_checkout(
            &workspace,
            &rimz::config::WorktreeConfig::default(),
            "plain",
        ),
        Err(rimz::worktree::WorktreeErr::NotLinkedWorktree { .. })
    ));
    let config = rimz::config::WorktreeConfig {
        dir: "checkouts".to_owned(),
        ..Default::default()
    };
    let plain = env.project_root.join("checkouts/plain");
    std::fs::create_dir_all(&plain).expect("plain directory");
    let other = env.project_root.join("checkouts/other");
    std::fs::create_dir_all(&other).expect("other repository directory");
    init_repo(&other);
    let linked = env.project_root.join("checkouts/linked-other");
    git_stdout(
        &other,
        &[
            "worktree",
            "add",
            "-b",
            "linked-other",
            linked.to_str().expect("path"),
        ],
    );
    for name in ["plain", "other", "linked-other"] {
        assert!(
            matches!(
                rimz::worktree::resolve_unmanaged_launch_checkout(&workspace, &config, name),
                Err(rimz::worktree::WorktreeErr::NotLinkedWorktree { .. })
            ),
            "{name} must not be accepted as a worktree of this repository"
        );
    }
}

#[test]
fn worktree_remove_distinguishes_missing_from_unmarked() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.rimz()
        .args(["worktree", "remove", "ghost"])
        .assert()
        .failure()
        .stderr(contains("no worktree `ghost` in"))
        .stderr(contains("none exist"));

    let plain = env.home_root.join("project-worktrees/plain");
    std::fs::create_dir_all(&plain).expect("create unmarked directory");
    env.rimz()
        .args(["worktree", "remove", "plain"])
        .assert()
        .failure()
        .stderr(contains(
            "worktree `plain` is not a RimZ-managed worktree at",
        ));
}

#[test]
fn worktree_sweep_previews_then_removes_only_safe_checkouts() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "landed"])
        .assert()
        .success();
    env.rimz()
        .args(["worktree", "new", "unlanded"])
        .assert()
        .success();
    let landed = env.home_root.join("project-worktrees/landed");
    let pending = env.home_root.join("project-worktrees/unlanded");
    commit_file(&pending, "feature.txt", "unlanded\n", "unlanded work");

    env.rimz()
        .args(["worktree", "sweep", "--dry-run"])
        .assert()
        .success()
        .stdout(contains("would remove 1"))
        .stdout(contains("kept, unlanded work (1)"))
        .stdout(contains(
            "nothing was removed; run `rimz worktree sweep` to remove the 1",
        ));
    assert!(landed.exists(), "dry run keeps landed checkout");

    env.rimz()
        .args(["worktree", "sweep"])
        .assert()
        .success()
        .stdout(contains("removed 1"))
        .stdout(contains("kept, unlanded work (1)"));
    assert!(!landed.exists(), "safe checkout is swept");
    assert!(pending.exists(), "unmerged checkout is retained");
    let removed: Vec<Value> = env
        .read_events()
        .into_iter()
        .map(|event| serde_json::from_str::<Value>(event.params.get()).unwrap())
        .filter(|event| event["name"] == "worktree.removed")
        .collect();
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0]["payload"]["name"], "landed");
}

/// A run of installed workflow `workflow` started in worktree `tree`, waiting on a watch.
fn waiting_workflow(
    env: &Env,
    tree: &str,
    workflow: &str,
) -> (
    rimz::ids::WorkflowRunId,
    rimz::disk::paths::WorkflowRunPaths,
) {
    let dir = env.rimz_home().join("workflows").join(workflow);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("workflow.js"),
        format!(
            "export const meta = {{ name: '{workflow}', description: 'a fixture' }}\n\
             export default async function () {{ return await watch({{ when: 'pr=merged' }}) }}\n"
        ),
    )
    .unwrap();
    let output = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", workflow, "-w", tree])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let id: rimz::ids::WorkflowRunId = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .expect("the receipt names the run")
        .parse()
        .unwrap();
    let paths = env.state_path_for(&env.project_root).workflow_run(&id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !run_record(&paths)
        .open
        .values()
        .any(|step| matches!(step.work, rimz::store::workflow_run::Work::Watch))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "run {id} never watched"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    (id, paths)
}

fn run_record(paths: &rimz::disk::paths::WorkflowRunPaths) -> rimz::store::workflow_run::Record {
    rimz::store::workflow_run::load(paths).unwrap().unwrap()
}

#[test]
fn workflow_runs_hold_listing_sweeps_cleanup_and_removal_but_not_merge() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "followup"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/followup");
    let (id, _) = waiting_workflow(&env, "followup", "hold");
    for args in [
        vec!["worktree", "sweep", "--dry-run", "--json"],
        vec!["worktree", "sweep", "--json"],
        vec!["gc", "--dry-run", "--json"],
    ] {
        let output = env.rimz().args(&args).assert().success();
        let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        let sweep = if args[0] == "gc" {
            &report["worktrees"]
        } else {
            &report
        };
        assert_eq!(sweep["kept"][0]["reasons"], serde_json::json!(["in_use"]));
        assert_eq!(
            sweep["kept"][0]["holders"]["workflow_runs"],
            serde_json::json!([{"id":id}])
        );
    }
    let output = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(rows[0]["holders"]["workflow_runs"][0]["id"], id.as_str());
    for verb in ["list", "sweep"] {
        env.rimz()
            .args(["worktree", verb])
            .assert()
            .success()
            .stdout(contains(format!("workflow run {id}")));
    }
    env.rimz()
        .args(["worktree", "cleanup"])
        .arg(&path)
        .arg("--non-interactive")
        .assert()
        .success();
    assert!(path.exists());
    env.rimz()
        .args(["worktree", "remove", "followup"])
        .assert()
        .failure()
        .stderr(
            contains(format!("is in use by workflow run {id}"))
                .and(contains(format!("rimz workflow cancel {id}")))
                .and(contains("--force")),
        );
    env.rimz()
        .args(["worktree", "merge", "followup", "--yes"])
        .assert()
        .success();
    env.rimz()
        .args(["workflow", "cancel", id.as_str()])
        .assert()
        .success();
    env.rimz()
        .args(["worktree", "remove", "followup"])
        .assert()
        .success();
    assert!(!path.exists());
}

#[test]
fn worktree_protections_cover_open_workflow_step_base_in_another_worktree() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    for tree in ["caller", "target"] {
        env.rimz()
            .args(["worktree", "new", tree])
            .assert()
            .success();
    }
    let target_path = env.home_root.join("project-worktrees/target");
    let inner_dir = env.rimz_home().join("workflows/inner-hold");
    std::fs::create_dir_all(&inner_dir).unwrap();
    std::fs::write(
        inner_dir.join("workflow.js"),
        "export const meta = { name: 'inner-hold', description: 'Inner watch' }\n\
         export default async function () { return await watch({ when: 'pr=merged' }) }\n",
    )
    .unwrap();
    let outer_dir = env.rimz_home().join("workflows/outer-hold");
    std::fs::create_dir_all(&outer_dir).unwrap();
    std::fs::write(
        outer_dir.join("workflow.js"),
        format!(
            "export const meta = {{ name: 'outer-hold', description: 'Calls inner in target' }}\n\
             export default async function () {{\n\
               return await workflow({{ name: 'inner-hold', cwd: {} }})\n\
             }}\n",
            serde_json::to_string(&target_path.display().to_string()).unwrap()
        ),
    )
    .unwrap();

    let output = env
        .rimz()
        .current_dir(&env.project_root)
        .args(["workflow", "run", "outer-hold", "-w", "caller"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let id: rimz::ids::WorkflowRunId = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("wf_"))
        .expect("the receipt names the run")
        .parse()
        .unwrap();
    let paths = env.state_path_for(&env.project_root).workflow_run(&id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !run_record(&paths)
        .open
        .values()
        .any(|step| matches!(step.work, rimz::store::workflow_run::Work::Watch))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "run {id} never opened its inner watch: {:?}",
            run_record(&paths)
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    // Both `add_workflow_runs` (`list` / `sweep`) and `explicit_removal_protections` (`remove`)
    // protect `target` as well as `caller`.
    let listed: Value = serde_json::from_slice(
        &env.rimz()
            .args(["worktree", "list", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    for tree in ["caller", "target"] {
        let row = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == tree)
            .unwrap_or_else(|| panic!("missing worktree {tree}: {listed:#}"));
        assert_eq!(
            row["holders"]["workflow_runs"],
            serde_json::json!([{ "id": id }]),
            "{tree}: {row:#}"
        );
    }

    let sweep: Value = serde_json::from_slice(
        &env.rimz()
            .args(["worktree", "sweep", "--dry-run", "--json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    let kept_target = sweep["kept"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "target")
        .unwrap_or_else(|| panic!("target not kept by sweep: {sweep:#}"));
    assert_eq!(
        kept_target["holders"]["workflow_runs"],
        serde_json::json!([{ "id": id }]),
        "{kept_target:#}"
    );

    env.rimz()
        .args(["worktree", "remove", "target"])
        .assert()
        .failure()
        .stderr(
            contains(format!("is in use by workflow run {id}"))
                .and(contains(format!("rimz workflow cancel {id}")))
                .and(contains("--force")),
        );

    env.rimz()
        .args(["worktree", "remove", "target", "--force"])
        .assert()
        .success()
        .stdout(contains(format!(
            "canceled workflow run {id} · worktree removed"
        )));
    assert!(!target_path.exists());
    assert_worktree_canceled_run(&paths);
}

fn assert_worktree_canceled_run(paths: &rimz::disk::paths::WorkflowRunPaths) {
    let ended = run_record(paths).ended.expect("the run ended");
    assert_eq!(ended.ending, rimz::store::workflow_run::Ending::Canceled);
}

#[cfg(unix)]
#[test]
fn forced_removal_cancels_runs_of_every_room_through_a_symlink_but_not_when_removal_fails() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let physical = env.home_root.join("physical-trees");
    std::fs::create_dir(&physical).unwrap();
    std::os::unix::fs::symlink(&physical, env.home_root.join("project-worktrees")).unwrap();
    for name in ["demo", "other"] {
        env.rimz()
            .args(["worktree", "new", name])
            .assert()
            .success();
    }
    let path = env.home_root.join("project-worktrees/demo");
    let (id, paths) = waiting_workflow(&env, "demo", "hold");
    let (_, other) = waiting_workflow(&env, "other", "hold");
    // A run another room holds in the removed checkout is canceled too, in its own room.
    let (far_id, here) = waiting_workflow(&env, "demo", "far");
    let elsewhere = env.home_root.join("elsewhere");
    env.record(&elsewhere);
    let far = env.state_path_for(&elsewhere).workflow_run(&far_id);
    std::fs::create_dir_all(far.home.parent().unwrap()).unwrap();
    std::fs::rename(&here.home, &far.home).unwrap();
    git(
        &env.project_root,
        &["worktree", "lock", path.to_str().unwrap()],
    );
    env.rimz()
        .args(["worktree", "remove", "demo", "--force"])
        .assert()
        .failure();
    assert!(path.exists());
    assert!(run_record(&paths).ended.is_none());
    assert!(run_record(&far).ended.is_none());
    git(
        &env.project_root,
        &["worktree", "unlock", path.to_str().unwrap()],
    );
    let output = env
        .rimz()
        .args(["worktree", "remove", "demo", "--force"])
        .assert()
        .success()
        .stderr(contains("is in use by workflow run"))
        .stderr(contains(format!("workflow run {id}")))
        .stderr(contains(format!("workflow run {far_id}")));
    assert!(!path.exists());
    assert_worktree_canceled_run(&paths);
    assert_worktree_canceled_run(&far);
    assert!(!here.home.exists());
    assert!(run_record(&other).ended.is_none());
    let text = std::str::from_utf8(&output.get_output().stdout).unwrap();
    assert!(
        text.find("removed demo").unwrap()
            < text
                .find(&format!("canceled workflow run {id} · worktree removed"))
                .unwrap()
    );
    assert!(text.contains(&format!(
        "canceled workflow run {far_id} · worktree removed"
    )));
}

#[test]
fn forced_removal_rereads_runs_after_the_removed_hook() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let (finished_id, _) = waiting_workflow(&env, "demo", "finished");
    let (late_id, late) = waiting_workflow(&env, "demo", "late");
    let staged = env.home_root.join("late-record.json");
    std::fs::rename(&late.record, &staged).unwrap();
    let hook = r#"[agents.worktree.hooks]
removed = '''"$RIMZ_BIN" workflow cancel "$RIMZ_TEST_FINISHED_RUN" &&
mv "$RIMZ_TEST_LATE_RECORD" "$RIMZ_TEST_LATE_DEST"'''
"#;
    std::fs::write(env.rimz_home().join("config.toml"), hook).unwrap();
    env.rimz()
        .args(["worktree", "remove", "demo", "--force"])
        .env("RIMZ_BIN", env.rimz_bin())
        .env("RIMZ_TEST_FINISHED_RUN", finished_id.as_str())
        .env("RIMZ_TEST_LATE_RECORD", staged)
        .env("RIMZ_TEST_LATE_DEST", &late.record)
        .assert()
        .success()
        .stdout(contains(format!(
            "canceled workflow run {late_id} · worktree removed"
        )))
        .stdout(contains(format!("canceled workflow run {finished_id}")).not());
    assert_worktree_canceled_run(&late);
    assert_worktree_canceled_run(
        &env.state_path_for(&env.project_root)
            .workflow_run(&finished_id),
    );
}

#[test]
fn forced_removal_reports_a_cancel_error_and_still_cancels_other_runs() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let (broken_id, broken) = waiting_workflow(&env, "demo", "broken");
    let (healthy_id, healthy) = waiting_workflow(&env, "demo", "healthy");
    // Cancel reads no definition, so a journal it cannot append to is what fails it.
    let _ = std::fs::remove_file(&broken.journal);
    std::fs::create_dir(&broken.journal).unwrap();
    env.rimz()
        .args(["worktree", "remove", "demo", "--force"])
        .assert()
        .code(1)
        .stdout(contains("removed demo"))
        .stdout(contains(format!(
            "canceled workflow run {healthy_id} · worktree removed"
        )))
        .stderr(contains(format!(
            "failed to cancel workflow run {broken_id}"
        )))
        .stderr(contains(format!("rimz workflow cancel {broken_id}")))
        .stderr(contains("Is a directory"));
    assert!(!env.home_root.join("project-worktrees/demo").exists());
    assert_worktree_canceled_run(&healthy);
    assert!(run_record(&broken).ended.is_none());
}

#[test]
fn loop_tasks_hold_sweep_listing_and_cleanup_but_not_explicit_removal() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "followup"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/followup");
    std::fs::write(
        env.rimz_home().join("loop.toml"),
        format!(
            "[tasks.nightly]\nargs = ['true']\ntimeout = '1m'\nroot = '{}'\ndir = '{}'\ncron = '0 * * * *'\n",
            env.project_root.display(),
            path.display()
        ),
    )
    .unwrap();
    for args in [
        vec!["worktree", "sweep", "--json"],
        vec!["worktree", "sweep", "--dry-run", "--json"],
    ] {
        let output = env.rimz().args(args).assert().success();
        let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(
            report["kept"][0]["holders"]["loop_tasks"],
            serde_json::json!(["nightly"])
        );
        assert_eq!(report["kept"][0]["reasons"], serde_json::json!(["in_use"]));
    }
    let output = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(
        rows[0]["holders"]["loop_tasks"],
        serde_json::json!(["nightly"])
    );
    env.rimz()
        .args(["worktree", "list"])
        .assert()
        .success()
        .stdout(contains("loop task nightly"));
    env.rimz()
        .args(["worktree", "sweep"])
        .assert()
        .success()
        .stdout(contains("loop task nightly"));
    env.rimz()
        .args(["worktree", "cleanup"])
        .arg(&path)
        .arg("--non-interactive")
        .assert()
        .success();
    assert!(path.exists());
    env.rimz()
        .args(["worktree", "merge", "followup", "--yes"])
        .assert()
        .success();
    env.rimz()
        .args(["worktree", "remove", "followup"])
        .assert()
        .success();
    assert!(!path.exists());
}

#[test]
fn team_boards_hold_sweep_listing_and_cleanup_but_not_explicit_removal() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let path = team_worktree(&env, "followup", "Stage: Build (@coder)\n");
    for args in [
        vec!["worktree", "sweep", "--dry-run", "--json"],
        vec!["worktree", "sweep", "--json"],
    ] {
        let output = env.rimz().args(args).assert().success();
        let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(report["removed"], serde_json::json!([]));
        assert_eq!(report["kept"][0]["reasons"], serde_json::json!(["in_use"]));
        assert_eq!(
            report["kept"][0]["holders"]["teams"],
            serde_json::json!(["forge"])
        );
    }
    let output = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .assert()
        .success();
    let rows: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(rows[0]["holders"]["teams"], serde_json::json!(["forge"]));
    assert_eq!(rows[0]["reasons"], serde_json::json!(["in_use"]));
    env.rimz()
        .args(["worktree", "list"])
        .assert()
        .success()
        .stdout(contains("team forge").and(contains("1 in use")));
    env.rimz()
        .args(["worktree", "sweep"])
        .assert()
        .success()
        .stdout(contains("kept, in use").and(contains("team forge")));
    let output = env
        .rimz()
        .args(["gc", "--dry-run", "--json"])
        .assert()
        .success();
    let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(
        report["worktrees"]["kept"][0]["holders"]["teams"],
        serde_json::json!(["forge"])
    );
    assert_eq!(
        report["worktrees"]["kept"][0]["reasons"],
        serde_json::json!(["in_use"])
    );
    env.rimz()
        .args(["worktree", "cleanup"])
        .arg(&path)
        .arg("--non-interactive")
        .assert()
        .success();
    assert!(path.exists());
    env.rimz()
        .args(["worktree", "merge", "followup", "--yes"])
        .assert()
        .success();
    env.rimz()
        .args(["worktree", "remove", "followup"])
        .assert()
        .success();
    assert!(!path.exists());
}

#[test]
fn team_boards_hold_cleanup_until_done() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let path = team_worktree(&env, "followup", "Stage: Build (@coder)\n");
    env.rimz()
        .args(["worktree", "cleanup"])
        .arg(&path)
        .arg("--non-interactive")
        .assert()
        .success();
    assert!(path.exists(), "unfinished team keeps its checkout");
    assert!(git_succeeds(
        &env.project_root,
        &["show-ref", "--verify", "refs/heads/followup"]
    ));
    std::fs::write(path.join(".rimz/team/blackboard.md"), "Stage: Done\n").unwrap();
    env.rimz()
        .args(["worktree", "cleanup"])
        .arg(&path)
        .arg("--non-interactive")
        .assert()
        .success();
    assert!(!path.exists(), "Done releases the checkout");
    assert!(!git_succeeds(
        &env.project_root,
        &["show-ref", "--verify", "refs/heads/followup"]
    ));
}

#[test]
fn dangling_team_link_does_not_hold_cleanup() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let path = team_worktree(&env, "followup", "Stage: Build\n");
    std::fs::remove_dir_all(env.home_root.join("team-run-followup")).unwrap();
    env.rimz()
        .args(["worktree", "cleanup"])
        .arg(&path)
        .arg("--non-interactive")
        .assert()
        .success();
    assert!(!path.exists());
}

fn team_worktree(env: &Env, name: &str, board: &str) -> std::path::PathBuf {
    env.rimz()
        .args(["worktree", "new", name])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join(name);
    let run = env.home_root.join(format!("team-run-{name}"));
    std::fs::create_dir(&run).unwrap();
    std::fs::write(run.join("blackboard.md"), board).unwrap();
    std::fs::write(run.join("run.json"), r#"{"team":"forge"}"#).unwrap();
    std::fs::create_dir_all(path.join(".rimz")).unwrap();
    std::os::unix::fs::symlink(&run, path.join(".rimz/team")).unwrap();
    rimz::worktree::exclude_team_scratch(&path, &["/.rimz/team".to_owned()]);
    assert!(git_stdout(&path, &["status", "--porcelain"]).is_empty());
    path
}

#[test]
fn team_board_listing_failure_refuses_automatic_sweep() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let path = team_worktree(&env, "followup", "Stage: Build\n");
    let real_git = which::which("git").unwrap();
    let bin = env.home_root.join("failing-git");
    let log = env.home_root.join("list-calls");
    crate::common::write_path_shim(
        &bin,
        "git",
        r#"
case " $* " in
    *' worktree list '*)
        printf 'list\n' >> "$RIMZ_TEST_GIT_LOG"
        printf 'worktree listing unavailable\n' >&2
        exit 1
        ;;
esac
exec "$RIMZ_TEST_REAL_GIT" "$@"
"#,
    );
    for args in [
        vec!["worktree", "sweep"],
        vec!["worktree", "sweep", "--dry-run"],
        vec!["gc", "--json"],
        vec!["gc", "--dry-run", "--json"],
    ] {
        std::fs::write(&log, "").unwrap();
        let mut command = env.rimz();
        command
            .args(&args)
            .env("PATH", path_with_front(&bin))
            .env("RIMZ_TEST_REAL_GIT", &real_git)
            .env("RIMZ_TEST_GIT_LOG", &log);
        if args[0] == "worktree" {
            command.assert().code(1).stderr(contains(
                "reading protection facts before sweeping worktrees",
            ));
        } else {
            let output = command.assert().success();
            let report: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
            assert_eq!(report["worktrees"]["skipped"], "list_failed");
        }
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "list\n",
            "{args:?}: one enumeration attempt"
        );
        assert!(path.exists());
    }
}

#[test]
fn loop_source_failure_refuses_sweep_and_keeps_wrapper_checkout() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "followup"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/followup");
    let source = env.rimz_home().join("loop.toml");
    std::fs::write(&source, "broken toml").unwrap();
    for args in [
        vec!["worktree", "sweep"],
        vec!["worktree", "sweep", "--dry-run"],
    ] {
        env.rimz()
            .args(args)
            .assert()
            .code(1)
            .stderr(contains(source.display().to_string()));
        assert!(path.exists());
    }
    env.rimz()
        .args(["worktree", "cleanup"])
        .arg(&path)
        .arg("--non-interactive")
        .assert()
        .success();
    assert!(path.exists());
    env.rimz().args(["worktree", "list"]).assert().success();
}

#[test]
fn worktree_list_state_summary_and_bare_default() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    env.rimz()
        .args(["worktree", "list"])
        .assert()
        .success()
        .stdout(contains(
            "1 worktrees in ~/project-worktrees · 1 removable (rimz worktree sweep)",
        ))
        .stdout(contains("STATE"))
        .stdout(contains("HOLDERS"))
        .stdout(contains("landed"))
        .stdout(contains("MERGED").not());
    let path = env.home_root.join("project-worktrees/demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    std::fs::write(path.join("dirty.txt"), "dirty\n").unwrap();
    env.rimz()
        .args(["worktree"])
        .assert()
        .success()
        .stdout(contains("1 with unlanded work"))
        .stdout(contains("unlanded · dirty"));
}

#[test]
fn worktree_sweep_json_reports_all_reasons_and_no_store() {
    let env = Env::new();
    init_repo(&env.project_root);
    let skipped = env
        .rimz()
        .args(["worktree", "sweep", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(skipped.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&skipped.stdout).unwrap(),
        serde_json::json!({
            "dry_run": true, "skipped": "no_store", "removed": [], "kept": [], "failed": []
        })
    );
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    let preview = env
        .rimz()
        .args(["worktree", "sweep", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(preview.status.success());
    let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(
        preview["kept"][0]["reasons"],
        serde_json::json!(["unlanded"])
    );
    std::fs::write(path.join("dirty.txt"), "dirty\n").unwrap();
    let preview = env
        .rimz()
        .args(["worktree", "sweep", "--dry-run", "--json"])
        .output()
        .unwrap();
    let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(
        preview["kept"][0]["reasons"],
        serde_json::json!(["uncommitted_changes", "unlanded"])
    );
}

#[test]
fn worktree_remove_unlanded_names_count_target_and_restore_tip() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    env.rimz()
        .args(["worktree", "remove", "demo"])
        .assert()
        .failure()
        .stderr(contains(
            "has 1 commit not landed on main; run `rimz worktree merge demo`, or pass --force to delete it",
        ));
    commit_file(&path, "feature-two.txt", "feature two\n", "feature two");
    let tip = git_stdout(&path, &["rev-parse", "HEAD"]);
    env.rimz()
        .args(["worktree", "remove", "demo"])
        .assert()
        .failure()
        .stderr(contains(
            "has 2 commits not landed on main; run `rimz worktree merge demo`, or pass --force to delete them",
        ));
    env.rimz()
        .args(["worktree", "remove", "demo", "--force"])
        .assert()
        .success()
        .stdout(contains(format!(
            "branch deleted: demo was at {tip}; restore with `git branch demo {tip}`"
        )));
}

#[test]
fn worktree_remove_unknown_requires_landing_proof() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/demo");
    let mut marker = rimz::worktree::read_marker_for_worktree(&path)
        .unwrap()
        .unwrap();
    marker.base_branch = None;
    marker.base_ref = "0000000000000000000000000000000000000000".to_owned();
    let marker_path = path.join(git_stdout(
        &path,
        &["rev-parse", "--git-path", "rimz-worktree.json"],
    ));
    std::fs::write(marker_path, serde_json::to_vec(&marker).unwrap()).unwrap();
    git(&env.project_root, &["checkout", "--detach"]);
    git(&env.project_root, &["branch", "-D", "main"]);
    env.rimz().args(["worktree", "remove", "demo"]).assert().failure()
        .stderr(contains("has work RimZ cannot prove landed; land it yourself, or pass --force to delete its branch"));
    let listed = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(listed[0]["landed"].is_null());
    assert_eq!(listed[0]["reasons"], serde_json::json!(["unknown"]));
}

#[test]
fn worktree_sweep_previews_an_absent_room_but_refuses_mutation() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);

    env.rimz()
        .args(["worktree", "sweep", "--dry-run"])
        .assert()
        .success()
        .stdout(contains("sweep — skipped · no RimZ store here"));
    env.rimz()
        .args(["worktree", "sweep"])
        .assert()
        .failure()
        .stderr(contains("no room at").and(contains("rimz start")));
    assert!(!env.state_path_for(&env.project_root).root.exists());
}

#[cfg(unix)]
#[test]
fn worktree_cd_execs_the_user_shell_inside_the_named_checkout() {
    use std::os::unix::fs::PermissionsExt;

    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees/demo");
    let observed = env.home_root.join("cd-pwd");
    let shell = env.home_root.join("pwd-shell");
    std::fs::write(&shell, "#!/bin/sh\npwd > \"$RIMZ_TEST_CD_PWD\"\n").expect("write shell");
    let mut permissions = std::fs::metadata(&shell)
        .expect("shell metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&shell, permissions).expect("chmod shell");

    let (success, output) = worktree_pty(&env, &["cd", "demo"], "", Some(&shell));
    assert!(success, "{output}");
    assert!(
        output
            .contains("entered ~/project-worktrees/demo in a new shell; exit returns to ~/project"),
        "{output}"
    );

    assert_eq!(
        std::fs::read_to_string(observed)
            .expect("observed cwd")
            .trim(),
        worktree.display().to_string()
    );
}

#[test]
fn worktree_merge_lands_on_master_and_a_stacked_base_checkout() {
    for target in ["master", "stack/base"] {
        let env = Env::new();
        init_repo(&env.project_root);
        env.record(&env.project_root);
        let target_checkout = if target == "master" {
            git(&env.project_root, &["branch", "-m", "master"]);
            env.project_root.clone()
        } else {
            env.rimz()
                .args(["worktree", "new", "stack/base"])
                .assert()
                .success();
            let path = env.home_root.join("project-worktrees/stack-base");
            commit_file(&path, "base.txt", "base\n", "base");
            path
        };
        env.rimz()
            .args(["worktree", "new", "demo", "--base", target])
            .assert()
            .success();
        let path = env.home_root.join("project-worktrees/demo");
        commit_file(&path, "feature.txt", "feature\n", "feature");
        commit_file(&target_checkout, "advance.txt", "advance\n", "advance base");
        let before = git_stdout(&target_checkout, &["rev-parse", "HEAD"]);
        env.rimz()
            .args(["worktree", "merge", "demo", "--yes"])
            .assert()
            .success()
            .stdout(contains(format!("landed demo on {target}")));
        let head = git_stdout(&path, &["rev-parse", "HEAD"]);
        assert_eq!(git_stdout(&target_checkout, &["rev-parse", "HEAD"]), head);
        assert!(git_succeeds(
            &path,
            &["merge-base", "--is-ancestor", &before, &head]
        ));
        assert!(path.exists());
    }
}

#[test]
fn worktree_merge_fresh_maps_to_a_local_branch_but_list_waits_for_push() {
    for (target, remote_default, tracking) in [
        ("main", "main", true),
        ("master", "master", false),
        ("release", "main", true),
    ] {
        let env = Env::new();
        let repo = &env.project_root;
        init_repo(repo);
        env.record(repo);
        if remote_default != "main" {
            git(repo, &["branch", "-m", remote_default]);
        }
        let origin = env.home_root.join("origin.git");
        git(repo, &["clone", "--bare", ".", origin.to_str().unwrap()]);
        git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(repo, &["fetch", "origin"]);
        git(repo, &["remote", "set-head", "origin", "--auto"]);
        if target != remote_default {
            git(repo, &["checkout", "-b", target]);
        }
        let remote_ref = format!("origin/{remote_default}");
        if tracking {
            git(repo, &["branch", "--set-upstream-to", &remote_ref, target]);
        }
        env.rimz()
            .args(["worktree", "new", "demo", "--base", "fresh"])
            .assert()
            .success();
        let path = env.home_root.join("project-worktrees/demo");
        commit_file(&path, "feature.txt", "feature\n", "feature");
        commit_file(repo, "advance.txt", "advance\n", "advance target");
        env.rimz()
            .args(["worktree", "merge", "demo", "--yes"])
            .assert()
            .success()
            .stdout(contains(format!("landed demo on {target}")));
        assert_eq!(
            git_stdout(repo, &["rev-parse", "HEAD"]),
            git_stdout(&path, &["rev-parse", "HEAD"])
        );
        for pushed in [false, true] {
            if pushed {
                git(
                    repo,
                    &["push", "origin", &format!("{target}:{remote_default}")],
                );
            }
            let output = env
                .rimz()
                .args(["worktree", "list", "--json"])
                .output()
                .unwrap();
            assert!(output.status.success());
            let rows: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(rows[0]["base_branch"], remote_ref);
            assert_eq!(rows[0]["landed"], pushed);
        }
    }
}

#[test]
fn worktree_merge_fresh_requires_a_local_checked_out_target() {
    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    env.record(repo);
    let origin = env.home_root.join("origin.git");
    git(repo, &["clone", "--bare", ".", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["fetch", "origin"]);
    git(repo, &["remote", "set-head", "origin", "--auto"]);
    git(repo, &["branch", "--set-upstream-to=origin/main", "main"]);
    env.rimz()
        .args(["worktree", "new", "demo", "--base", "fresh"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    let before = git_stdout(&path, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "--detach"]);
    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .failure()
        .stderr(contains("main must be checked out"))
        .stderr(contains("origin/main must be checked out").not());
    git(repo, &["branch", "-D", "main"]);
    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .failure()
        .stderr(contains("no branch landing target"));
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), before);
}

#[test]
fn worktree_merge_uses_the_superseded_bases_comparison_target() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "base"])
        .assert()
        .success();
    let base = env.home_root.join("project-worktrees/base");
    commit_file(&base, "base.txt", "base\n", "base");
    env.rimz()
        .args(["worktree", "new", "demo", "--base", "base"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    commit_file(&env.project_root, "trunk.txt", "trunk\n", "trunk");
    git(&env.project_root, &["merge", "--squash", "base"]);
    git(&env.project_root, &["commit", "-m", "land base"]);
    let base_before = git_stdout(&base, &["rev-parse", "HEAD"]);
    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .success()
        .stdout(contains("landed demo on main"));
    assert_eq!(
        git_stdout(&env.project_root, &["rev-parse", "HEAD"]),
        git_stdout(&path, &["rev-parse", "HEAD"])
    );
    assert_eq!(git_stdout(&base, &["rev-parse", "HEAD"]), base_before);
}

#[test]
fn worktree_merge_requires_a_checked_out_branch_target() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    let before = git_stdout(&path, &["rev-parse", "HEAD"]);
    git(&env.project_root, &["checkout", "--detach"]);
    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .failure()
        .stderr(contains("main must be checked out"));
    git(&env.project_root, &["branch", "-D", "main"]);
    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .failure()
        .stderr(contains("no branch landing target"));
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), before);
}

#[test]
fn worktree_merge_without_a_terminal_requires_yes_and_changes_nothing() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    let before = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);
    env.rimz().args(["worktree", "merge", "demo"]).assert().failure()
        .stderr(contains("rimz worktree merge needs a terminal to confirm; pass --yes to land `demo` on `main` without asking"));
    assert_eq!(
        git_stdout(&env.project_root, &["rev-parse", "HEAD"]),
        before
    );
}

#[cfg(unix)]
fn worktree_pty(env: &Env, args: &[&str], answer: &str, shell: Option<&Path>) -> (bool, String) {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::Write;

    let pair = native_pty_system()
        .openpty(PtySize::default())
        .expect("open pty");
    let mut command = CommandBuilder::new(env.rimz().get_program());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
    command.arg("worktree");
    command.args(args);
    if let Some(shell) = shell {
        command.env("SHELL", shell);
        command.env("RIMZ_TEST_CD_PWD", env.home_root.join("cd-pwd"));
    }
    let mut reader = pair.master.try_clone_reader().expect("pty reader");
    let mut writer = pair.master.take_writer().expect("pty writer");
    let mut child = pair.slave.spawn_command(command).expect("spawn worktree");
    drop(pair.slave);
    writer.write_all(answer.as_bytes()).expect("answer prompt");
    let status = child.wait().expect("wait worktree");
    let mut output = String::new();
    reader.read_to_string(&mut output).expect("read pty output");
    (status.success(), output)
}

#[cfg(unix)]
#[test]
fn worktree_merge_prompts_and_declining_changes_nothing() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    let before = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);
    let (success, output) = worktree_pty(&env, &["merge", "demo"], "n\n", None);
    assert!(success, "{output}");
    assert!(output.contains("land demo on main? [y/N]"), "{output}");
    assert!(output.contains("nothing changed."), "{output}");
    assert_eq!(
        git_stdout(&env.project_root, &["rev-parse", "HEAD"]),
        before
    );
    let (success, output) = worktree_pty(&env, &["merge", "demo"], "y\n", None);
    assert!(success, "{output}");
    assert!(output.contains("landed demo on main"), "{output}");
    assert_eq!(
        git_stdout(&env.project_root, &["rev-parse", "HEAD"]),
        git_stdout(&path, &["rev-parse", "HEAD"])
    );
}

#[test]
fn worktree_path_cd_aliases_and_missing_names() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "feat/demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/feat-demo");
    env.rimz()
        .args(["worktree", "path", "feat/demo"])
        .assert()
        .success()
        .stdout(format!("{}\n", path.display()))
        .stderr("");
    env.rimz().args(["worktree", "cd", "feat/demo"]).assert().failure()
        .stderr(contains("rimz worktree cd needs a terminal; the tree is at ~/project-worktrees/feat-demo (`rimz worktree path feat/demo` prints it)"));
    env.rimz()
        .args(["worktree", "ls", "--json"])
        .assert()
        .success()
        .stdout(contains("feat-demo"));
    for verb in ["cd", "path", "merge", "remove"] {
        env.rimz().args(["worktree", verb, "feat-dmo"]).assert().failure()
            .stderr(contains("no worktree `feat-dmo` in ~/project-worktrees; did you mean `feat-demo`? `rimz worktree list` shows the 1 that exist"));
        env.rimz().args(["worktree", verb, "missing"]).assert().failure()
            .stderr(contains("no worktree `missing` in ~/project-worktrees; `rimz worktree list` shows the 1 that exist"));
    }
    env.rimz()
        .args(["worktree", "rm", "feat/demo"])
        .assert()
        .success()
        .stdout(contains("removed feat/demo"));
    assert!(!path.exists());
}

#[test]
fn worktree_new_reports_short_provenance_next_step_and_curated_json() {
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let base = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success()
        .stdout(contains(format!(
            "branch : demo, from main at {}",
            &base[..7]
        )))
        .stdout(contains(
            "next   : rimz agents <spec> -w demo    or    rimz worktree cd demo",
        ))
        .stdout(contains("base branch:").not())
        .stdout(contains("base   :").not());
    let output = env
        .rimz()
        .args(["worktree", "new", "feat/json", "--json"])
        .output()
        .expect("new json");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let row: Value = serde_json::from_slice(&output.stdout).expect("json receipt");
    assert_eq!(
        row,
        serde_json::json!({
            "name": "feat-json", "path": env.home_root.join("project-worktrees/feat-json"),
            "branch": "feat/json", "base_branch": "main", "base_ref": base, "reused": false,
            "external": null,
        })
    );
    git(&env.project_root, &["checkout", "--detach"]);
    env.rimz()
        .args(["worktree", "new", "detached"])
        .assert()
        .success()
        .stdout(contains(format!("branch : detached, from {}", &base[..7])));
}

#[test]
fn worktree_merge_rebases_then_fast_forwards_main() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees/demo");
    commit_file(&worktree, "feature.txt", "feature\n", "feature");
    commit_file(&env.project_root, "main.txt", "main\n", "advance main");
    let main_before = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);

    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .success()
        .stdout(contains("landed demo on main"))
        .stdout(contains("the worktree stays at ~/project-worktrees/demo; `rimz worktree remove demo` reclaims it"));

    let main_after = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);
    assert_eq!(main_after, git_stdout(&worktree, &["rev-parse", "HEAD"]));
    assert_ne!(main_before, main_after);
    assert!(
        Command::new("git")
            .current_dir(&env.project_root)
            .args(["merge-base", "--is-ancestor", &main_before, &main_after])
            .status()
            .expect("git merge-base")
            .success(),
        "rebased feature remains a fast-forward descendant of main"
    );
}

#[test]
fn worktree_merge_refuses_dirty_checkouts() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees/demo");
    std::fs::write(worktree.join("dirty.txt"), "dirty\n").expect("dirty worktree");

    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .failure()
        .stderr(contains("its checkout has local changes"));

    std::fs::remove_file(worktree.join("dirty.txt")).expect("clean worktree");
    std::fs::write(env.project_root.join("dirty.txt"), "dirty\n").expect("dirty main");
    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .failure()
        .stderr(contains("the main checkout has local changes"));
}

#[test]
fn worktree_merge_refuses_a_checkout_with_a_live_agent() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees/demo");
    let live_id = AgentSessionId::from("sess-live-merge-worker");
    let mut live =
        AgentLifecycleObservation::new(Some(live_id.clone()), LifecycleSignal::Registered);
    live.worktree_path = Some(worktree.display().to_string());
    live.worktree_branch = Some("demo".to_owned());
    live.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
        rimz::pane::RuntimeOwnerKind::Agent,
        live_id.as_str(),
        std::process::id(),
        None,
    ));
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &live,
        ))
        .expect("append live worktree session");

    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .failure()
        .stderr(contains(
            "cannot merge worktree `demo`: it is in use by @claude",
        ));
}

#[test]
fn worktree_merge_refuses_an_in_progress_git_operation() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    std::fs::write(env.project_root.join(".git/MERGE_HEAD"), "pending\n")
        .expect("mark merge in progress");

    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .failure()
        .stderr(contains(
            "the main checkout has a Git operation in progress",
        ));
}

#[test]
fn worktree_merge_aborts_a_conflicting_rebase_without_advancing_main() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees/demo");
    std::fs::write(worktree.join("README.md"), "feature\n").expect("feature content");
    git(&worktree, &["add", "README.md"]);
    git(&worktree, &["commit", "-m", "feature conflict"]);
    let feature_before = git_stdout(&worktree, &["rev-parse", "HEAD"]);
    std::fs::write(env.project_root.join("README.md"), "main\n").expect("main content");
    git(&env.project_root, &["add", "README.md"]);
    git(&env.project_root, &["commit", "-m", "main conflict"]);
    let main_before = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);

    env.rimz()
        .args(["worktree", "merge", "demo", "--yes"])
        .assert()
        .failure()
        .stderr(contains(format!(
            "rebase onto {} failed",
            git_stdout(&env.project_root, &["symbolic-ref", "--short", "HEAD"])
        )))
        .stderr(contains("no commits were landed on main"))
        .stderr(contains("\r").not())
        .stderr(contains("git rebase --continue").not())
        .stderr(contains("git rebase --abort").not())
        .stderr(contains("git rebase --skip").not());

    assert_eq!(
        git_stdout(&env.project_root, &["rev-parse", "HEAD"]),
        main_before
    );
    assert_eq!(
        git_stdout(&worktree, &["rev-parse", "HEAD"]),
        feature_before
    );
    assert!(
        git_stdout(&worktree, &["status", "--porcelain"]).is_empty(),
        "failed rebase is aborted cleanly"
    );
}

#[test]
fn worktree_remove_leaves_candidate_cwd_before_git_removal() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");

    env.rimz()
        .current_dir(&path)
        .args(["worktree", "remove", "demo"])
        .assert()
        .success()
        .stdout(contains("removed demo"));

    assert!(!path.exists(), "worktree removed from inside its checkout");
}

#[test]
fn worktree_new_accepts_branch_style_name_and_removes_by_raw_spelling() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.rimz()
        .args(["worktree", "new", "feat/great"])
        .assert()
        .success()
        .stdout(contains("created feat-great"))
        .stdout(contains("branch : feat/great"));

    let path = env.home_root.join("project-worktrees").join("feat-great");
    assert!(path.is_dir(), "dashed worktree path exists");
    assert_eq!(
        git_stdout(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "feat/great"
    );

    env.rimz()
        .args(["worktree", "new", "feat-great"])
        .assert()
        .failure()
        .stderr(contains("worktree `feat-great` already exists"));

    env.rimz()
        .args(["worktree", "remove", "feat/great"])
        .assert()
        .success()
        .stdout(contains("removed feat/great"));
    assert!(!path.exists(), "slash spelling removes dashed worktree");
    assert!(
        !branch_exists(&env.project_root, "feat/great"),
        "slash branch deleted"
    );
}

#[test]
fn worktree_new_explicit_branch_overrides_branch_style_name() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.rimz()
        .args(["worktree", "new", "feat/great", "--branch", "other"])
        .assert()
        .success()
        .stdout(contains("created feat-great"))
        .stdout(contains("branch : other"));

    let path = env.home_root.join("project-worktrees").join("feat-great");
    assert_eq!(
        git_stdout(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "other"
    );
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert_eq!(marker.name, "feat-great");
    assert_eq!(marker.branch, "other");
}

#[test]
fn worktree_new_rejects_empty_base() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);

    env.rimz()
        .args(["worktree", "new", "demo", "--base", ""])
        .assert()
        .failure()
        .stderr(contains("base ref cannot be empty"));
}

#[test]
fn worktree_new_refuses_a_name_live_agents_hold_as_a_lane() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.install_agent_hooks("claude");
    crate::channel::register_idle_lane_agent(&env, "sess-lane", "demo", None);

    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .failure()
        .stderr(contains("channel `demo` is held by live agents"));
}

#[test]
fn worktree_new_checks_dashed_lane_for_branch_style_name() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.install_agent_hooks("claude");
    crate::channel::register_idle_lane_agent(&env, "sess-lane", "feat-great", None);

    env.rimz()
        .args(["worktree", "new", "feat/great"])
        .assert()
        .failure()
        .stderr(contains("channel `feat-great` is held by live agents"));
}

#[test]
fn worktree_new_archives_messages_for_recreated_channel() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let message_id = queue_channel_message(&env, "demo", "old work");

    env.rimz()
        .args(["worktree", "new", "demo", "--branch", "scratch"])
        .assert()
        .success();

    assert!(env.store().list_messages().expect("messages").is_empty());
    let archived = env
        .read_events()
        .into_iter()
        .find(|event| {
            event.method == "message.archived"
                && event.params_value()["message_id"] == message_id.as_str()
        })
        .expect("message");
    assert_eq!(archived.params_value()["reason"], "channel recreated");
}

#[test]
fn worktree_remove_archives_messages_for_removed_channel() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo", "--branch", "scratch"])
        .assert()
        .success();
    let worktree = env.home_root.join("project-worktrees").join("demo");
    let ghost_id = AgentSessionId::from("sess-removed-ghost");
    let mut ghost =
        AgentLifecycleObservation::new(Some(ghost_id.clone()), LifecycleSignal::Registered);
    ghost.worktree_path = Some(worktree.display().to_string());
    ghost.worktree_branch = Some("scratch".to_owned());
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &ghost,
        ))
        .expect("append stale worktree session");
    let message_id = queue_channel_message(&env, "demo", "old work");

    env.rimz()
        .args(["worktree", "remove", "demo"])
        .assert()
        .success();

    assert!(env.store().list_messages().expect("messages").is_empty());
    let archived = env
        .read_events()
        .into_iter()
        .find(|event| {
            event.method == "message.archived"
                && event.params_value()["message_id"] == message_id.as_str()
        })
        .expect("message");
    assert_eq!(archived.params_value()["reason"], "worktree removed");
    let store = env.store();
    let audit = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("audit projection");
    assert!(
        audit
            .agents
            .iter()
            .any(|agent| agent.agent_id == ghost_id && agent.ended_at.is_some())
    );
    let runtime = store
        .runtime_projection(rimz::RuntimeScope::Runtime)
        .expect("runtime projection");
    assert!(
        runtime
            .agents
            .iter()
            .all(|agent| agent.agent_id != ghost_id)
    );
}

#[test]
fn worktree_remove_refuses_while_a_live_agent_works_there() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo", "--branch", "scratch"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    let live_id = AgentSessionId::from("sess-live-worker");
    let mut live =
        AgentLifecycleObservation::new(Some(live_id.clone()), LifecycleSignal::Registered);
    live.worktree_path = Some(path.display().to_string());
    live.worktree_branch = Some("scratch".to_owned());
    live.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
        rimz::pane::RuntimeOwnerKind::Agent,
        live_id.as_str(),
        std::process::id(),
        None,
    ));
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &live,
        ))
        .expect("append live worktree session");

    env.rimz()
        .args(["worktree", "remove", "demo"])
        .assert()
        .failure()
        .stderr(contains("worktree `demo` is in use by @claude"))
        .stderr(contains("use --force to remove it"));
    assert!(path.exists(), "refusal keeps the checkout");

    let listed = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed[0]["reasons"], serde_json::json!(["in_use"]));
    assert!(
        listed[0]["holders"]["agents"][0]
            .as_str()
            .unwrap()
            .starts_with("@claude")
    );
    let preview = env
        .rimz()
        .args(["worktree", "sweep", "--dry-run", "--json"])
        .output()
        .unwrap();
    let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview["kept"][0]["reasons"], listed[0]["reasons"]);
    assert_eq!(preview["kept"][0]["holders"], listed[0]["holders"]);

    env.rimz()
        .args(["worktree", "remove", "demo", "--force"])
        .assert()
        .success()
        .stderr(contains("warning: worktree `demo` is in use by"));
    assert!(!path.exists(), "--force removes it anyway");
}

#[test]
fn worktree_remove_survives_history_append_failure() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    queue_channel_message(&env, "demo", "old work");
    block_message_history(&env);

    env.rimz()
        .args(["worktree", "remove", "demo"])
        .assert()
        .success()
        .stderr(contains("cannot append terminal message history"));

    assert!(!path.exists(), "removal survives history failure");
    assert_messages_archived_without_history(&env);
}

#[test]
fn worktree_remove_reports_live_queue_failure_after_removal() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    let tip = git_stdout(&path, &["rev-parse", "HEAD"]);
    let (_, workflow) = waiting_workflow(&env, "demo", "hold");
    queue_channel_message(&env, "demo", "old work");
    let queue_file = env.store().paths().messages_dir.join("messages.jsonl");
    std::fs::remove_file(&queue_file).expect("remove live queue file");
    std::fs::create_dir(&queue_file).expect("block live queue access with a directory");
    env.rimz()
        .args(["worktree", "remove", "demo", "--force"])
        .output()
        .expect("remove command")
        .assert()
        .code(1)
        .stdout(contains("removed demo\n"))
        .stdout(contains(format!(
            "branch deleted: demo was at {tip}; restore with `git branch demo {tip}`"
        )))
        .stderr(contains("archiving messages for removed worktree channel"))
        .stderr(contains(format!(
            "cannot access {}: Is a directory",
            queue_file.display()
        )));

    assert!(!path.exists(), "removal completes before the queue failure");
    assert!(!branch_exists(&env.project_root, "demo"));
    assert_worktree_canceled_run(&workflow);
    assert!(
        !env.read_events()
            .iter()
            .any(|event| event.method == "message.archived")
    );
}

#[cfg(unix)]
#[test]
fn worktree_cleanup_retires_sessions_and_archives_messages_after_removal() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo", "--branch", "scratch"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    let ghost_id = AgentSessionId::from("sess-cleanup-ghost");
    let mut ghost =
        AgentLifecycleObservation::new(Some(ghost_id.clone()), LifecycleSignal::Registered);
    ghost.worktree_path = Some(path.display().to_string());
    ghost.worktree_branch = Some("scratch".to_owned());
    ghost.runtime_owner = Some(rimz::pane::RuntimeOwner::new(
        rimz::pane::RuntimeOwnerKind::Agent,
        ghost_id.as_str(),
        u32::MAX,
        None,
    ));
    env.store()
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "rimz-test",
            "claude",
            "SessionStart",
            &ghost,
        ))
        .expect("append stale worktree session");
    let message_id = queue_channel_message(&env, "demo", "old work");

    env.rimz()
        .args([
            "worktree",
            "cleanup",
            path.to_str().expect("utf-8 path"),
            "--non-interactive",
        ])
        .assert()
        .success();

    assert!(!path.exists(), "cleanup removed worktree");
    assert!(env.store().list_messages().expect("messages").is_empty());
    let archived = env
        .read_events()
        .into_iter()
        .find(|event| {
            event.method == "message.archived"
                && event.params_value()["message_id"] == message_id.as_str()
        })
        .expect("archived message");
    assert_eq!(archived.params_value()["reason"], "worktree removed");
    let store = env.store();
    let audit = store
        .runtime_projection(rimz::RuntimeScope::Audit)
        .expect("audit projection");
    assert!(
        audit
            .agents
            .iter()
            .any(|agent| agent.agent_id == ghost_id && agent.ended_at.is_some())
    );
    let runtime = store
        .runtime_projection(rimz::RuntimeScope::Runtime)
        .expect("runtime projection");
    assert!(
        runtime
            .agents
            .iter()
            .all(|agent| agent.agent_id != ghost_id)
    );
}

#[test]
fn worktree_cleanup_survives_history_append_failure() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    queue_channel_message(&env, "demo", "old work");
    block_message_history(&env);

    env.rimz()
        .args([
            "worktree",
            "cleanup",
            path.to_str().expect("utf-8 path"),
            "--non-interactive",
        ])
        .assert()
        .success();

    assert!(!path.exists(), "cleanup survives history failure");
    assert_messages_archived_without_history(&env);
}

#[test]
fn worktree_gc_survives_history_append_failure() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    queue_channel_message(&env, "demo", "old work");
    block_message_history(&env);

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("removed: demo"))
        .stderr(contains("cannot append terminal message history"));

    assert!(!path.exists(), "gc removal survives history failure");
    assert_messages_archived_without_history(&env);
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_fetches_github_style_ref() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, trunk) = publish_pr_ref(&env, "refs/pull/1/head");
    configure_github_origin_rewrite(&env);
    let shim_dir = write_gh_pr_head_shim(&env, gh_same_repo_head());

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .success()
        .stdout(contains("created pr-1"))
        .stdout(contains("branch : feature"));

    let path = env.home_root.join("project-worktrees").join("pr-1");
    assert_eq!(
        git_stdout(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "feature"
    );
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    assert_eq!(
        git_stdout(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "origin/feature"
    );
    commit_file(&path, "pushed.txt", "pushed\n", "push from PR worktree");
    git(&path, &["push"]);
    assert_eq!(
        git_stdout(
            &env.home_root.join("origin.git"),
            &["rev-parse", "refs/heads/feature"]
        ),
        git_stdout(&path, &["rev-parse", "HEAD"]),
        "plain push advances the PR head branch"
    );
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert_eq!(marker.base_branch.as_deref(), Some("main"));
    assert_eq!(marker.base_ref, trunk);

    let list = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .output()
        .unwrap();
    assert!(list.status.success(), "{list:?}");
    let rows: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(rows[0]["name"], "pr-1", "{rows}");
    assert_eq!(rows[0]["from_pr"], 1, "{rows}");
    let list = env.rimz().args(["worktree", "list"]).output().unwrap();
    let table = String::from_utf8_lossy(&list.stdout);
    assert!(list.status.success(), "{table}");
    let header = table
        .lines()
        .find(|line| line.starts_with("WORKTREE"))
        .unwrap();
    let row = table.lines().find(|line| line.starts_with("pr-1")).unwrap();
    assert_eq!(
        header.split_whitespace().take(3).collect::<Vec<_>>(),
        ["WORKTREE", "BRANCH", "PR"],
        "{table}"
    );
    assert_eq!(
        row.split_whitespace().take(3).collect::<Vec<_>>(),
        ["pr-1", "feature", "1"],
        "{table}"
    );
}

#[test]
fn worktree_new_from_pr_url_fetches_gitlab_ref() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, _trunk) = publish_pr_ref(&env, "refs/merge-requests/1/head");
    configure_origin_rewrite(&env, "https://gitlab.com/org/repo.git");

    env.rimz()
        .args([
            "worktree",
            "new",
            "--from-pr",
            "https://gitlab.com/org/repo/-/merge_requests/1",
        ])
        .assert()
        .success()
        .stdout(contains("created pr-1"))
        .stdout(contains("branch : pr-1"))
        .stdout(contains(
            "  review : review-only checkout (origin has no supported forge CLI); pushes are not configured\n",
        ))
        .stdout(contains("install ").not());

    let path = env.home_root.join("project-worktrees").join("pr-1");
    assert_eq!(
        git_stdout(&path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "pr-1"
    );
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    assert!(
        !git_succeeds(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "review-only checkout has no upstream"
    );
    assert_eq!(
        git_stdout(&env.project_root, &["for-each-ref", "refs/rimz/"]),
        "",
        "temporary PR ref is cleaned up"
    );
}

#[test]
fn worktree_new_rejects_pr_url_for_another_repository() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    publish_pr_ref(&env, "refs/pull/1/head");
    configure_origin_rewrite(&env, "https://github.com/org/repo.git");

    env.rimz()
        .args([
            "worktree",
            "new",
            "--from-pr",
            "https://github.com/other/repo/pull/1",
        ])
        .assert()
        .failure()
        .stderr(contains(
            "PR URL targets `other/repo` but origin is `org/repo`",
        ));

    assert!(!env.home_root.join("project-worktrees/pr-1").exists());
    assert_eq!(
        git_stdout(&env.project_root, &["for-each-ref", "refs/rimz/"]),
        ""
    );
}

#[test]
fn worktree_new_root_refuses_before_reading_the_pr() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    env.rimz()
        .args(["worktree", "new", "root", "--from-pr", "1"])
        .assert()
        .failure()
        .stderr(contains(
            "`root` is the project checkout's lane; pick another worktree name",
        ))
        .stderr(contains("PR").not());
    assert!(!env.home_root.join("project-worktrees/root").exists());
}

#[test]
fn worktree_new_from_pr_at_a_taken_name_checks_the_url_then_refuses() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    publish_pr_ref_without_branch(&env, "refs/pull/1/head");
    env.rimz()
        .args([
            "worktree",
            "new",
            "review",
            "--from-pr",
            "1",
            "--allow-external",
        ])
        .assert()
        .success();

    let output = env
        .rimz()
        .args(["worktree", "new", "review", "--from-pr", "2"])
        .output()
        .expect("run worktree new");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("worktree `review` already exists at "),
        "{stderr}"
    );
    assert!(!stderr.contains("not requested PR"), "{stderr}");

    configure_origin_rewrite(&env, "https://github.com/org/repo.git");
    let output = env
        .rimz()
        .args([
            "worktree",
            "new",
            "review",
            "--from-pr",
            "https://github.com/other/repo/pull/1",
        ])
        .output()
        .expect("run worktree new");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("PR URL targets `other/repo` but origin is `org/repo`"),
        "{stderr}"
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_adopts_matching_local_branch() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    git(&env.project_root, &["branch", "feature", pr_head.as_str()]);
    configure_github_origin_rewrite(&env);
    let shim_dir = write_gh_pr_head_shim(&env, gh_same_repo_head());

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .success();

    let path = env.home_root.join("project-worktrees/pr-1");
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    assert_eq!(
        git_stdout(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "origin/feature"
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_adopts_matching_local_branch_from_gt() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    git(&env.project_root, &["branch", "feature", pr_head.as_str()]);
    configure_gitea_origin_rewrite(&env);
    let shim_dir = write_gt_pr_head_shim(&env, gt_same_repo_head());

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .success()
        .stdout(contains("branch : feature"));

    let path = env.home_root.join("project-worktrees/pr-1");
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    assert_eq!(
        git_stdout(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "origin/feature"
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_fast_forwards_ancestor_local_branch() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, trunk) = publish_pr_ref(&env, "refs/pull/1/head");
    git(&env.project_root, &["branch", "feature", trunk.as_str()]);
    configure_github_origin_rewrite(&env);
    let shim_dir = write_gh_pr_head_shim(&env, gh_same_repo_head());

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .success();

    let path = env.home_root.join("project-worktrees/pr-1");
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    assert_eq!(
        git_stdout(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "origin/feature"
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_refuses_diverged_local_branch() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    publish_pr_ref(&env, "refs/pull/1/head");
    git(&env.project_root, &["checkout", "-b", "feature"]);
    commit_file(&env.project_root, "local.txt", "local\n", "diverge locally");
    let local = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);
    git(&env.project_root, &["checkout", "main"]);
    configure_github_origin_rewrite(&env);
    let shim_dir = write_gh_pr_head_shim(&env, gh_same_repo_head());

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .failure()
        .stderr(contains(PR_BRANCH_AHEAD_REFUSAL));
    assert_eq!(
        git_stdout(&env.project_root, &["rev-parse", "feature"]),
        local
    );
    assert!(!env.home_root.join("project-worktrees/pr-1").exists());
}

const PR_BRANCH_AHEAD_REFUSAL: &str = "local PR branch `feature` conflicts with the remote head (it has commits the PR head lacks; rename or delete it, or check it out yourself); resolve the local branch or pass --branch <name> for a review-only checkout";

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_refuses_branch_checked_out_elsewhere() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    git(&env.project_root, &["branch", "feature", pr_head.as_str()]);
    let other = env.home_root.join("other-feature");
    git(
        &env.project_root,
        &[
            "worktree",
            "add",
            other.to_str().expect("utf8 worktree"),
            "feature",
        ],
    );
    configure_github_origin_rewrite(&env);
    let shim_dir = write_gh_pr_head_shim(&env, gh_same_repo_head());

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .failure()
        .stderr(contains("local PR branch `feature` conflicts"))
        .stderr(contains("does not manage"));
}

/// A tree that takes the PR's branch while the fetch runs stops the checkout as one that held it
/// before: the branch stays where it was and no tree is created.
#[cfg(unix)]
#[test]
fn worktree_new_from_pr_refuses_a_branch_checked_out_during_the_fetch() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (_, trunk) = publish_pr_ref(&env, "refs/pull/1/head");
    git(&env.project_root, &["branch", "feature", trunk.as_str()]);
    let other = env.home_root.join("other-feature");
    let upload_pack = env.home_root.join("upload-pack");
    std::fs::write(
        &upload_pack,
        format!(
            "#!/bin/sh\ngit -C '{}' worktree add '{}' feature >/dev/null 2>&1\nexec git upload-pack \"$@\"\n",
            env.project_root.display(),
            other.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(
        &upload_pack,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    git(
        &env.project_root,
        &[
            "config",
            "remote.origin.uploadpack",
            upload_pack.to_str().expect("utf8 path"),
        ],
    );
    configure_github_origin_rewrite(&env);
    let shim_dir = write_gh_pr_head_shim(&env, gh_same_repo_head());

    let output = env
        .rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(
        stderr.lines().find_map(|line| line.strip_prefix("error: ")),
        Some(
            format!(
                "local PR branch `feature` conflicts with the remote head (it is checked out at {}, which RimZ does not manage; free the branch there or remove that checkout); resolve the local branch or pass --branch <name> for a review-only checkout",
                other.canonicalize().unwrap().display()
            )
            .as_str()
        ),
        "{stderr}"
    );
    assert_eq!(
        git_stdout(&env.project_root, &["rev-parse", "feature"]),
        trunk
    );
    assert!(!env.home_root.join("project-worktrees/pr-1").exists());
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_reuses_marked_head_and_preserves_channel() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    env.rimz()
        .args(["worktree", "new", "feature", "--base", &head])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/feature");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .unwrap()
        .unwrap();
    queue_channel_message(&env, "feature", "keep this");
    configure_github_origin_rewrite(&env);
    let shim = write_gh_pr_head_shim(&env, gh_same_repo_head());
    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim))
        .assert()
        .success()
        .stdout(contains("reused feature"));
    assert_eq!(
        rimz::worktree::read_marker_for_worktree(&path).unwrap(),
        Some(marker)
    );
    assert!(!env.home_root.join("project-worktrees/pr-1").exists());
    assert_eq!(env.store().list_messages().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn worktree_new_root_from_pr_reuses_an_existing_managed_root() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    env.rimz()
        .args(["worktree", "new", "feature", "--base", &head])
        .assert()
        .success();
    // A managed tree named `root`, as a binary before the trunk-name rule made it.
    let trees = env.home_root.join("project-worktrees");
    let path = trees.join("root");
    let mut marker = rimz::worktree::read_marker_for_worktree(&trees.join("feature"))
        .unwrap()
        .unwrap();
    git(
        &env.project_root,
        &[
            "worktree",
            "move",
            trees.join("feature").to_str().unwrap(),
            path.to_str().unwrap(),
        ],
    );
    marker.name = "root".to_owned();
    marker.worktree_path.clone_from(&path);
    let git_dir =
        std::path::PathBuf::from(git_stdout(&path, &["rev-parse", "--absolute-git-dir"]).trim());
    std::fs::write(
        git_dir.join("rimz-worktree.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    configure_github_origin_rewrite(&env);
    let shim = write_gh_pr_head_shim(&env, gh_same_repo_head());

    env.rimz()
        .args(["worktree", "new", "root", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim))
        .assert()
        .success()
        .stdout(contains("reused root"));
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_names_the_tree_recording_the_pr_and_stops() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    configure_github_origin_rewrite(&env);
    let shim = write_gh_pr_head_shim(&env, gh_same_repo_head());
    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim))
        .assert()
        .success()
        .stdout(contains("created pr-1"));
    let path = env.home_root.join("project-worktrees/pr-1");
    let git_dir =
        std::path::PathBuf::from(git_stdout(&path, &["rev-parse", "--absolute-git-dir"]).trim());
    let marker = std::fs::read(git_dir.join("rimz-worktree.json")).unwrap();
    // The PR head moves on origin; only a fetch would move this clone's tracking ref.
    let tree = format!("{pr_head}^{{tree}}");
    let advanced = git_stdout(
        &env.project_root,
        &[
            "commit-tree",
            tree.as_str(),
            "-p",
            pr_head.as_str(),
            "-m",
            "advance",
        ],
    );
    let publish = format!("{advanced}:refs/heads/advanced");
    git(&env.project_root, &["push", "origin", publish.as_str()]);
    git(
        &env.home_root.join("origin.git"),
        &["update-ref", "refs/heads/feature", advanced.as_str()],
    );

    // A forge CLI that always fails: the stop consults neither it nor the network.
    let failing = env.home_root.join("failing-forge-bin");
    std::fs::create_dir_all(&failing).unwrap();
    std::fs::write(failing.join("gh"), "#!/bin/sh\nexit 97\n").unwrap();
    std::fs::set_permissions(
        failing.join("gh"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&failing))
        .assert()
        .success()
        .stdout(contains("reused pr-1"))
        .stdout(contains(
            "next   : rimz agents <spec> -w pr-1    or    rimz worktree cd pr-1",
        ));
    let output = env
        .rimz()
        .args([
            "worktree",
            "new",
            "other",
            "--from-pr",
            "https://github.com/org/repo/pull/1",
            "--branch",
            "review-x",
            "--json",
        ])
        .env("PATH", path_with_front(&failing))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["name"], "pr-1", "{json}");
    assert_eq!(json["reused"], true, "{json}");

    assert!(!env.home_root.join("project-worktrees/other").exists());
    assert_eq!(
        git_stdout(
            &env.project_root,
            &["rev-parse", "refs/remotes/origin/feature"]
        ),
        pr_head
    );
    assert_eq!(
        git_stdout(&env.project_root, &["rev-parse", "refs/heads/feature"]),
        pr_head
    );
    assert_eq!(
        std::fs::read(git_dir.join("rimz-worktree.json")).unwrap(),
        marker
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_names_the_holder_over_a_name_and_refuses_another_prs() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    env.rimz()
        .args(["worktree", "new", "feature", "--base", &head])
        .assert()
        .success();
    configure_github_origin_rewrite(&env);
    let shim = write_gh_pr_head_shim(&env, gh_same_repo_head());
    env.rimz()
        .args(["worktree", "new", "other", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim))
        .assert()
        .success()
        .stdout(contains("reused feature"));
    assert!(!env.home_root.join("project-worktrees/other").exists());
    let path = env.home_root.join("project-worktrees/feature");
    let mut marker = rimz::worktree::read_marker_for_worktree(&path)
        .unwrap()
        .unwrap();
    assert_eq!(marker.from_pr, None, "the stop records no PR");

    marker.from_pr = Some(2);
    let git_dir =
        std::path::PathBuf::from(git_stdout(&path, &["rev-parse", "--absolute-git-dir"]).trim());
    std::fs::write(
        git_dir.join("rimz-worktree.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    env.rimz()
        .args(["worktree", "new", "other", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim))
        .assert()
        .failure()
        .stderr(contains(
            "worktree `feature` was created from PR 2, not requested PR 1; it holds the PR's branch, so launch into it with `rimz agents <spec> -w feature`, or remove it with `rimz worktree remove feature` and rerun `rimz worktree new --from-pr 1`",
        ))
        .stderr(contains("--worktree").not());
    assert!(!env.home_root.join("project-worktrees/other").exists());
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_stops_at_a_behind_holder_without_moving_it() {
    if git_missing() {
        return;
    }
    for dirty in [false, true] {
        let env = Env::new();
        env.record(&env.project_root);
        let (head, trunk) = publish_pr_ref(&env, "refs/pull/1/head");
        env.rimz()
            .args(["worktree", "new", "feature", "--base", &trunk])
            .assert()
            .success();
        let path = env.home_root.join("project-worktrees/feature");
        if dirty {
            std::fs::write(path.join("feature.txt"), "uncommitted").unwrap();
        }
        configure_github_origin_rewrite(&env);
        git(
            &env.project_root,
            &["update-ref", "-d", "refs/remotes/origin/feature"],
        );
        let shim = write_gh_pr_head_shim(&env, gh_same_repo_head());
        env.rimz()
            .args(["worktree", "new", "--from-pr", "1"])
            .env("PATH", path_with_front(&shim))
            .assert()
            .success()
            .stdout(contains("reused feature"));
        assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), trunk);
        assert!(!git_succeeds(
            &env.project_root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "refs/remotes/origin/feature"
            ]
        ));
        assert_ne!(trunk, head);
        if dirty {
            assert_eq!(
                std::fs::read_to_string(path.join("feature.txt")).unwrap(),
                "uncommitted"
            );
        }
        let marker = rimz::worktree::read_marker_for_worktree(&path)
            .unwrap()
            .unwrap();
        assert_eq!(marker.from_pr, None);
    }
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_refuses_main_and_other_pr_holders() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    git(&env.project_root, &["checkout", "-b", "feature", &head]);
    configure_github_origin_rewrite(&env);
    let shim = write_gh_pr_head_shim(&env, gh_same_repo_head());
    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim))
        .assert()
        .failure()
        .stderr(contains("main checkout"));
    git(&env.project_root, &["checkout", "main"]);
    env.rimz()
        .args(["worktree", "new", "--from-pr", "2"])
        .env("PATH", path_with_front(&shim))
        .assert()
        .success();
    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim))
        .assert()
        .failure()
        .stderr(contains("not requested PR 1"));
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_rebased_and_conflicting_tips_do_not_move() {
    if git_missing() {
        return;
    }
    for holder in [false, true] {
        for rebased in [false, true] {
            let env = Env::new();
            env.record(&env.project_root);
            let (head, trunk) = publish_pr_ref(&env, "refs/pull/1/head");
            git(&env.project_root, &["checkout", "-b", "feature", &trunk]);
            if rebased {
                commit_file(&env.project_root, "base.txt", "base\n", "new base");
                git(&env.project_root, &["cherry-pick", &head]);
            } else {
                commit_file(
                    &env.project_root,
                    "feature.txt",
                    "conflicting\n",
                    "local patch",
                );
            }
            let local = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);
            // For patch equivalence, keep only the common feature patch on the local side.
            if rebased {
                git(&env.project_root, &["push", "--force", "origin", "feature"]);
                git(&env.project_root, &["reset", "--hard", &head]);
            }
            let expected = if rebased { &head } else { &local };
            git(&env.project_root, &["checkout", "main"]);
            if holder {
                git(&env.project_root, &["branch", "-D", "feature"]);
                env.rimz()
                    .args(["worktree", "new", "feature", "--base", expected])
                    .assert()
                    .success();
            }
            configure_github_origin_rewrite(&env);
            let shim = write_gh_pr_head_shim(&env, gh_same_repo_head());
            let output = env
                .rimz()
                .args(["worktree", "new", "--from-pr", "1"])
                .env("PATH", path_with_front(&shim))
                .output()
                .unwrap();
            if holder {
                output.assert().success().stdout(contains("reused feature"));
            } else {
                output
                    .assert()
                    .failure()
                    .stderr(contains(PR_BRANCH_AHEAD_REFUSAL));
                assert!(!env.home_root.join("project-worktrees/pr-1").exists());
            }
            assert_eq!(
                git_stdout(&env.project_root, &["rev-parse", "feature"]),
                *expected
            );
        }
    }
}

#[test]
fn worktree_new_from_pr_without_forge_cli_is_review_only() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, _) = publish_pr_ref_without_branch(&env, "refs/pull/1/head");

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1", "--allow-external"])
        .assert()
        .success()
        .stdout(contains("branch : pr-1"))
        .stdout(contains(
            "  review : review-only checkout (origin has no supported forge CLI); pushes are not configured\n",
        ))
        .stdout(contains("install ").not());

    let path = env.home_root.join("project-worktrees/pr-1");
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    assert!(
        !git_succeeds(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "automatic review branch has no upstream"
    );

    env.rimz()
        .args([
            "worktree",
            "new",
            "explicit-review",
            "--from-pr",
            "1",
            "--branch",
            "review-1",
            "--allow-external",
        ])
        .assert()
        .success()
        .stdout(contains("reused pr-1"));
    assert!(
        !env.home_root
            .join("project-worktrees/explicit-review")
            .exists()
    );

    let pr_two = format!("{pr_head}:refs/pull/2/head");
    git(&env.project_root, &["push", "origin", pr_two.as_str()]);
    env.rimz()
        .args([
            "worktree",
            "new",
            "explicit-review",
            "--from-pr",
            "2",
            "--branch",
            "review-2",
            "--allow-external",
        ])
        .assert()
        .success()
        .stdout(contains("branch : review-2"));
    let path = env.home_root.join("project-worktrees/explicit-review");
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    assert!(
        !git_succeeds(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "explicit review branch has no upstream"
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_from_pr_missing_forge_cli_advises_installing_it() {
    if git_missing() {
        return;
    }
    let real_git = which::which("git").unwrap();
    for (label, configure, expected_cli) in [
        ("github", configure_github_origin_rewrite as fn(&Env), "gh"),
        ("gitea", configure_gitea_origin_rewrite as fn(&Env), "gt"),
    ] {
        let env = Env::new();
        env.record(&env.project_root);
        let (pr_head, _) = publish_pr_ref_without_branch(&env, "refs/pull/1/head");
        configure(&env);

        let git_only_bin = env.home_root.join(format!("git-only-{label}"));
        std::fs::create_dir_all(&git_only_bin).unwrap();
        std::os::unix::fs::symlink(&real_git, git_only_bin.join("git")).unwrap();

        env.rimz()
            .args(["worktree", "new", "--from-pr", "1", "--allow-external"])
            .env("PATH", &git_only_bin)
            .assert()
            .success()
            .stdout(contains("branch : pr-1"))
            .stdout(contains(format!(
                "  review : review-only checkout (`{expected_cli}` is not installed); pushes are not configured — install {expected_cli} for a pushable checkout\n"
            )));

        let path = env.home_root.join("project-worktrees/pr-1");
        assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    }
}

/// An outside head stops an unattended checkout with the warning and the flag, before any tree
/// exists; the flag checks it out, and the record names the flag and the calling agent. A second
/// checkout names that tree and asks nothing.
#[test]
fn worktree_new_from_outside_pr_needs_allow_external_and_records_it() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, _) = publish_pr_ref_without_branch(&env, "refs/pull/1/head");
    let path = env.home_root.join("project-worktrees/pr-1");

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .assert()
        .failure()
        .stderr(contains(format!(
            "rimz: warning: PR #1 is external: its head {} is on no branch of origin, so its \
             code is not verified",
            &pr_head[..7]
        )))
        .stderr(contains(
            "PR #1 was not checked out; pass --allow-external to check it out anyway",
        ))
        .stderr(contains("then launch again").not());
    assert!(!path.exists());
    assert!(!git_succeeds(
        &env.project_root,
        &["rev-parse", "--verify", "refs/heads/pr-1"]
    ));
    assert_eq!(
        git_stdout(&env.project_root, &["for-each-ref", "refs/rimz/"]),
        ""
    );

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1", "--allow-external"])
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch-young-cable")
        .env("RIMZ_AGENT_NAME", "young-cable")
        .assert()
        .success()
        .stderr(contains("  checking it out on --allow-external"))
        .stdout(contains("created pr-1"))
        .stdout(contains(
            "  source : external, allowed by --allow-external from @young-cable",
        ));
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    let record = rimz::worktree::ExternalCheckout {
        confirmed_by: rimz::worktree::ConfirmedBy::Flag,
        agent: Some("young-cable".to_owned()),
    };
    assert_eq!(
        rimz::worktree::read_marker_for_worktree(&path)
            .expect("read marker")
            .expect("marker")
            .external,
        Some(record)
    );

    // The tree exists, so a second checkout names it without a terminal, a warning, or the flag.
    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .assert()
        .success()
        .stdout(contains("reused pr-1"))
        .stdout(contains("  source : external, allowed by --allow-external"))
        .stderr(contains("warning").not())
        .stderr(contains("external").not());
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);

    env.rimz()
        .args(["worktree", "list"])
        .assert()
        .success()
        .stdout(contains("unlanded · external"));
    let output = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .output()
        .expect("list json");
    let rows: serde_json::Value = serde_json::from_slice(&output.stdout).expect("list json");
    assert_eq!(
        rows[0]["external"],
        serde_json::json!({"confirmed_by": "flag", "agent": "young-cable"}),
        "{rows}"
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_from_fork_pr_tracks_fork_from_gh() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (_pr_head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    configure_github_origin_rewrite(&env);
    let shim_dir = write_gh_pr_head_shim(&env, gh_fork_head());

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .success()
        .stdout(contains("branch : feature"))
        .stdout(contains(
            "pushes : https://github.com/alice/fork.git refs/heads/feature",
        ));

    let path = env.home_root.join("project-worktrees/pr-1");
    assert_eq!(
        git_stdout(&path, &["config", "--get", "branch.feature.remote"]),
        "https://github.com/alice/fork.git"
    );
    assert_eq!(
        git_stdout(&path, &["config", "--get", "branch.feature.merge"]),
        "refs/heads/feature"
    );
    assert_eq!(
        git_stdout(&env.project_root, &["for-each-ref", "refs/rimz/"]),
        "",
        "temporary PR ref is cleaned up"
    );
    commit_file(&path, "fork-push.txt", "pushed\n", "push fork PR worktree");
    git(&path, &["push"]);
    assert_eq!(
        git_stdout(
            &env.home_root.join("origin.git"),
            &["rev-parse", "refs/heads/feature"]
        ),
        git_stdout(&path, &["rev-parse", "HEAD"])
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_from_fork_pr_tracks_fork_from_gt() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, _) = publish_pr_ref(&env, "refs/pull/1/head");
    configure_gitea_origin_rewrite(&env);
    let shim_dir = write_gt_pr_head_shim(&env, gt_fork_head());

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .success()
        .stdout(contains("branch : feature"))
        .stdout(contains(
            "pushes : https://gitea.example.test/alice/fork.git refs/heads/feature",
        ));

    let path = env.home_root.join("project-worktrees/pr-1");
    assert_eq!(git_stdout(&path, &["rev-parse", "HEAD"]), pr_head);
    assert_eq!(
        git_stdout(&path, &["config", "--get", "branch.feature.remote"]),
        "https://gitea.example.test/alice/fork.git"
    );
    assert_eq!(
        git_stdout(&path, &["config", "--get", "branch.feature.merge"]),
        "refs/heads/feature"
    );
    assert_eq!(
        git_stdout(&env.project_root, &["for-each-ref", "refs/rimz/"]),
        "",
        "temporary PR ref is cleaned up"
    );
    commit_file(&path, "fork-push.txt", "pushed\n", "push fork PR worktree");
    git(&path, &["push"]);
    assert_eq!(
        git_stdout(
            &env.home_root.join("origin.git"),
            &["rev-parse", "refs/heads/feature"]
        ),
        git_stdout(&path, &["rev-parse", "HEAD"])
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_from_fork_pr_prefixes_local_branch_collision() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (pr_head, _) = publish_pr_ref_without_branch(&env, "refs/pull/1/head");
    configure_github_origin_rewrite(&env);
    git(&env.project_root, &["branch", "feature", "main"]);
    let shim_dir = write_gh_pr_head_shim(&env, gh_fork_head());

    env.rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .failure()
        .stderr(contains(format!(
            "rimz: warning: PR #1 is external: its head {} from alice/fork is on no branch of \
             origin, so its code is not verified",
            &pr_head[..7]
        )))
        .stderr(contains(
            "PR #1 was not checked out; pass --allow-external to check it out anyway",
        ));
    assert!(!env.home_root.join("project-worktrees/pr-1").exists());
    env.rimz()
        .args(["worktree", "new", "--from-pr", "1", "--allow-external"])
        .env("PATH", path_with_front(&shim_dir))
        .assert()
        .success()
        .stdout(contains("branch : alice/feature"))
        .stdout(contains(
            "push   : git push https://github.com/alice/fork.git HEAD:feature",
        ));

    let path = env.home_root.join("project-worktrees/pr-1");
    assert_eq!(
        git_stdout(&path, &["config", "--get", "branch.alice/feature.merge"]),
        "refs/heads/feature"
    );
}

#[test]
fn worktree_new_seeds_files_from_worktreeinclude() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    // Untracked files that `git worktree add` would not carry over.
    std::fs::write(env.project_root.join(".env"), "SECRET=1").expect("write .env");
    std::fs::create_dir_all(env.project_root.join("config")).expect("config dir");
    std::fs::write(env.project_root.join("config/local.toml"), "a = 1").expect("write local");
    std::fs::write(
        env.project_root.join(".worktreeinclude"),
        ".env\nconfig/*.toml\n",
    )
    .expect("write include");

    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success()
        .stdout(contains("seeded : 2 file(s) from .worktreeinclude"));

    let path = env.home_root.join("project-worktrees").join("demo");
    assert_eq!(
        std::fs::read_to_string(path.join(".env")).expect("seeded .env"),
        "SECRET=1"
    );
    assert!(
        path.join("config/local.toml").is_file(),
        "seeded glob match"
    );
}

#[test]
fn worktree_new_without_include_seeds_nothing() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);

    // A pattern that matches nothing still creates the worktree; no seed report.
    std::fs::write(env.project_root.join(".worktreeinclude"), "missing.txt\n")
        .expect("write include");

    let out = env
        .rimz()
        .args(["worktree", "new", "demo"])
        .output()
        .expect("spawn new");
    assert!(out.status.success(), "worktree still created");
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("seeded"),
        "no files seeded"
    );
    assert!(
        !env.home_root
            .join("project-worktrees")
            .join("demo")
            .join("missing.txt")
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn worktree_new_symlinks_dirs_from_worktreelink_without_dirtying_checkout() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    std::fs::create_dir_all(env.project_root.join("node_modules/pkg")).expect("node_modules");
    std::fs::write(
        env.project_root.join("node_modules/pkg/index.js"),
        "module.exports = 1\n",
    )
    .expect("write module");
    std::fs::write(env.project_root.join(".worktreelink"), "node_modules\n")
        .expect("write worktreelink");

    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success()
        .stdout(contains("linked : 1 dir(s) from .worktreelink"));

    let path = env.home_root.join("project-worktrees").join("demo");
    let linked = path.join("node_modules");
    assert!(
        std::fs::symlink_metadata(&linked)
            .expect("link metadata")
            .is_symlink(),
        "linked dir is a symlink"
    );
    assert_eq!(
        linked.canonicalize().expect("linked canonical"),
        env.project_root
            .join("node_modules")
            .canonicalize()
            .expect("source canonical")
    );
    assert_eq!(
        git_stdout(&path, &["status", "--porcelain"]),
        "",
        ".worktreelink symlink is registered in git info/exclude"
    );
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert!(
        rimz::worktree::inspect(&path, &marker, &rimz::worktree::ProtectionSet::default(),)
            .expect("inspect")
            .removable(),
        "the linked dir does not block cleanup"
    );
}

#[test]
fn worktree_remove_refuses_dirty_without_force() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    std::fs::write(path.join("dirty.txt"), "dirty\n").expect("dirty file");

    env.rimz()
        .args(["worktree", "remove", "demo"])
        .assert()
        .failure()
        .stderr(contains(
            "has uncommitted changes (1 files); commit or stash them",
        ));

    env.rimz()
        .args(["worktree", "remove", "demo", "--force"])
        .assert()
        .success()
        .stdout(contains(format!(
            "restore with `git branch demo {}`",
            git_stdout(&env.project_root, &["rev-parse", "HEAD"])
        )));
    assert!(!path.exists(), "force removes dirty worktree");
}

#[test]
fn worktree_new_with_at_base_keeps_pending_commits() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo", "--base", "@"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert_eq!(
        marker.base_branch.as_deref(),
        Some("main"),
        "`@` is captured as the creation-time branch, not the linked worktree HEAD"
    );

    commit_file(&path, "feature.txt", "feature\n", "feature");
    assert_eq!(
        rimz::worktree::inspect(&path, &marker, &rimz::worktree::ProtectionSet::default(),)
            .expect("status")
            .status
            .landed,
        rimz::worktree::LandedVerdict::Unlanded,
        "the clean commit is still pending on main"
    );

    env.rimz()
        .args(["worktree", "remove", "demo"])
        .assert()
        .failure()
        .stderr(contains("--force"));

    assert!(path.exists(), "pending @-based worktree is kept");
    assert!(
        branch_exists(&env.project_root, "demo"),
        "pending @-based branch is kept"
    );
}

#[cfg(unix)]
#[test]
fn agents_exec_clean_exit_leaves_clean_worktree_until_gc() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    let mut child = spawn_agent_exec_once(&env, &path, "clean");

    wait_for_ready(
        &mut child,
        &env.home_root.join("clean.ready"),
        &env.home_root.join("clean.pid"),
    );
    let _status = wait_for_exit(&mut child, &env.home_root.join("clean.pid"));

    assert!(
        path.exists(),
        "clean quit leaves worktree for shell inspection"
    );
    assert!(
        branch_exists(&env.project_root, "demo"),
        "clean quit keeps worktree branch"
    );

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("worktrees"))
        .stdout(contains("1 removed"))
        .stdout(contains("removed: demo"));

    wait_for_path_absent(&path, "clean worktree removed by gc");
    assert!(
        !branch_exists(&env.project_root, "demo"),
        "worktree branch deleted by gc"
    );
    assert!(
        !git_stdout(&env.project_root, &["worktree", "list", "--porcelain"])
            .contains(&path.display().to_string()),
        "git worktree list forgets the gc-removed worktree"
    );
}

#[cfg(unix)]
#[test]
fn agents_exec_sighup_keeps_worktree_with_inflight_relaunch() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    seed_agent_launch(
        &env,
        &path,
        "launch_inflight",
        "inflight",
        AgentLaunchState::Starting,
    );
    let mut child = spawn_agent_exec(&env, &path, "inflight");

    wait_for_ready(
        &mut child,
        &env.home_root.join("inflight.ready"),
        &env.home_root.join("inflight.pid"),
    );
    signal_child(&child, nix::sys::signal::Signal::SIGHUP);
    let _status = wait_for_exit(&mut child, &env.home_root.join("inflight.pid"));

    assert!(path.exists(), "in-flight relaunch pins worktree cleanup");
    assert!(
        branch_exists(&env.project_root, "demo"),
        "in-flight relaunch pins worktree branch"
    );
}

#[cfg(unix)]
#[test]
fn agents_exec_missing_worktree_path_fails_launch_without_spawning() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    let missing = env.home_root.join("project-worktrees").join("missing");
    let store = env.store();
    let record = rimz::store::run::RunRecord::new(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        rimz::agents::PermissionMode::Auto,
        "missing".to_owned(),
        missing.clone(),
    );
    let run_id = record.run_id.clone();
    rimz::harness::run::create(store.paths(), &record).expect("create run");
    seed_agent_launch(
        &env,
        &missing,
        "launch_missing",
        "missing-agent",
        AgentLaunchState::Starting,
    );
    let shim_dir = write_codex_spawn_marker_shim(&env);
    let ready = env.home_root.join("missing.ready");

    let mut request = worktree_exec_request(&missing);
    request.run_id = Some(run_id.clone());
    request.identity.name = Some("missing-agent".to_owned());
    request.identity.launch_id = Some("launch_missing".to_owned());
    env.rimz()
        .args(exec_args(&env, &request))
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_READY", &ready)
        .assert()
        .failure()
        .stderr(contains("refusing to launch the agent in the project root"));

    assert!(!ready.exists(), "agent shim was not spawned");
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id.as_str() == "launch_missing")
        .expect("failed launch remains in roster");
    assert_eq!(agent.status, rimz::agents::AgentStatus::Failed);
    let run = rimz::harness::run::load(store.paths(), &run_id).expect("load run");
    assert_eq!(run.status, rimz::store::run::RunStatus::Failed);
}

#[cfg(unix)]
#[test]
fn agents_exec_sighup_keeps_dirty_and_pending_worktrees() {
    assert_sighup_keeps_worktree("dirty", |_, path| {
        std::fs::write(path.join("dirty.txt"), "dirty\n").expect("dirty file");
    });
    assert_sighup_keeps_worktree("ahead", |_, path| {
        let marker = rimz::worktree::read_marker_for_worktree(path)
            .expect("read marker")
            .expect("marker");
        commit_file(path, "feature.txt", "feature\n", "feature");
        assert_eq!(
            rimz::worktree::inspect(path, &marker, &rimz::worktree::ProtectionSet::default(),)
                .expect("status")
                .status
                .landed,
            rimz::worktree::LandedVerdict::Unlanded,
            "clean local commit is pending until it lands on the base"
        );
    });
}

#[cfg(unix)]
fn assert_sighup_keeps_worktree(label: &str, setup: impl FnOnce(&Env, &Path)) {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    setup(&env, &path);
    let mut child = spawn_agent_exec(&env, &path, label);

    wait_for_ready(
        &mut child,
        &env.home_root.join(format!("{label}.ready")),
        &env.home_root.join(format!("{label}.pid")),
    );
    signal_child(&child, nix::sys::signal::Signal::SIGHUP);
    let _status = wait_for_exit(&mut child, &env.home_root.join(format!("{label}.pid")));

    assert!(path.exists(), "{label} worktree is kept after SIGHUP");
    assert!(
        branch_exists(&env.project_root, "demo"),
        "{label} worktree branch is kept"
    );
}

#[test]
fn worktree_remove_split_landed_succeeds_without_force() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    commit_two_files(
        &path,
        "feature a",
        "feature-a.txt",
        "a\n",
        "feature-b.txt",
        "b\n",
    );
    commit_file(&env.project_root, "feature-a.txt", "a\n", "feature a");
    commit_file(&env.project_root, "feature-b.txt", "b\n", "feature b");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert_eq!(
        rimz::worktree::inspect(&path, &marker, &rimz::worktree::ProtectionSet::default(),)
            .expect("status")
            .status
            .landed,
        rimz::worktree::LandedVerdict::Landed,
        "identical trees count as landed even when one branch commit landed as multiple base commits"
    );

    env.rimz()
        .args(["worktree", "remove", "demo"])
        .assert()
        .success()
        .stdout(contains("removed demo"));

    assert!(!path.exists(), "split-landed worktree removed");
    assert!(
        !branch_exists(&env.project_root, "demo"),
        "split-landed branch deleted after proof"
    );
}

#[test]
fn worktree_status_rebase_landed_with_shifted_context_is_landed() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    if !git_succeeds(
        &env.project_root,
        &["merge-tree", "--write-tree", "HEAD", "HEAD"],
    ) {
        crate::common::skip("git lacks merge-tree --write-tree");
        return;
    }
    commit_file(
        &env.project_root,
        "f.txt",
        "l1\nl2\nl3\nl4\nl5\nl6\nl7\n",
        "seed context",
    );
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");

    commit_file(
        &path,
        "f.txt",
        "l1\nl2\nl3\nl4-feature\nl5\nl6\nl7\n",
        "feature",
    );
    commit_file(
        &env.project_root,
        "f.txt",
        "l1\nl2\nl3\nl4\nl5\nl6-trunk\nl7\n",
        "trunk context",
    );
    commit_file(
        &env.project_root,
        "f.txt",
        "l1\nl2\nl3\nl4-feature\nl5\nl6-trunk\nl7\n",
        "rebased feature",
    );
    assert_ne!(
        git_stdout(&env.project_root, &["rev-parse", "main^{tree}"]),
        git_stdout(&path, &["rev-parse", "HEAD^{tree}"]),
        "trunk has an extra context-line edit, so the fixture reaches merge absorption"
    );
    assert_ne!(
        git_stdout(&path, &["rev-list", "--count", "main..HEAD"]),
        "0",
        "rebased landing has different commit IDs and remains ahead by ancestry"
    );
    assert!(
        !git_stdout(
            &path,
            &[
                "log",
                "--right-only",
                "--cherry-pick",
                "--no-merges",
                "--format=%H",
                "main...HEAD",
            ],
        )
        .is_empty(),
        "patch-id sees residue after context drift, so merge absorption proves landing"
    );
    assert_eq!(
        rimz::worktree::inspect(&path, &marker, &rimz::worktree::ProtectionSet::default(),)
            .expect("status")
            .status
            .landed,
        rimz::worktree::LandedVerdict::Landed,
        "rebase-landed content with shifted patch context is landed"
    );
}

#[test]
fn gc_sweeps_merged_worktree() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    git(&env.project_root, &["merge", "--ff-only", "demo"]);

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("worktrees"))
        .stdout(contains("1 removed"))
        .stdout(contains("removed: demo"));

    assert!(!path.exists(), "gc swept merged worktree");
    assert!(
        !branch_exists(&env.project_root, "demo"),
        "gc deleted merged branch"
    );
}

#[test]
fn gc_sweeps_rewritten_worktree_whose_tip_tree_landed() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    if !git_succeeds(
        &env.project_root,
        &["merge-tree", "--write-tree", "HEAD", "HEAD"],
    ) {
        crate::common::skip("git lacks merge-tree --write-tree");
        return;
    }
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");

    commit_file(
        &path,
        "builder.txt",
        "builder.private.example\n",
        "record private builder",
    );
    git(&path, &["rm", "builder.txt"]);
    git(&path, &["commit", "-m", "remove private builder"]);
    commit_file(&path, "feature.txt", "feature\n", "finish feature");
    let branch_tree = git_stdout(&path, &["rev-parse", "HEAD^{tree}"]);

    commit_file(
        &env.project_root,
        "builder.txt",
        "builder.redacted.example\n",
        "record redacted builder",
    );
    git(&env.project_root, &["rm", "builder.txt"]);
    git(
        &env.project_root,
        &["commit", "-m", "remove redacted builder"],
    );
    commit_file(
        &env.project_root,
        "feature.txt",
        "feature\n",
        "land rewritten feature",
    );
    let landing_commit = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);
    assert_eq!(
        git_stdout(&env.project_root, &["rev-parse", "HEAD^{tree}"]),
        branch_tree,
        "rewritten history reaches the complete worktree tip tree"
    );

    commit_file(
        &env.project_root,
        "feature.txt",
        "feature advanced\n",
        "advance feature",
    );
    for index in 0..501 {
        let message = format!("advance main {index}");
        git(
            &env.project_root,
            &["commit", "--allow-empty", "-m", message.as_str()],
        );
    }

    assert_ne!(
        git_stdout(&env.project_root, &["rev-parse", "main^{tree}"]),
        branch_tree,
        "main advances beyond the previously landed worktree tree"
    );
    assert!(
        !git_succeeds(&path, &["merge-tree", "--write-tree", "main", "HEAD"]),
        "the later feature edit prevents merge absorption from proving landing"
    );
    let residue = git_stdout(
        &path,
        &[
            "log",
            "--right-only",
            "--cherry-pick",
            "--no-merges",
            "--format=%H",
            "main...HEAD",
        ],
    );
    assert_eq!(
        residue.lines().count(),
        2,
        "the rewritten transient commits remain as branch-side patch residue"
    );
    assert!(
        git_stdout(&path, &["log", "--format=%T", "HEAD..main"])
            .lines()
            .any(|tree| tree == branch_tree),
        "the exact worktree tip tree occurs in main's exclusive history"
    );
    assert!(
        git_stdout(
            &env.project_root,
            &["rev-list", "--count", &format!("{landing_commit}..main")],
        )
        .parse::<u32>()
        .expect("commit count")
            > 500,
        "the matching snapshot sits beyond the capped merge-tree scan"
    );
    assert_eq!(
        rimz::worktree::inspect(&path, &marker, &rimz::worktree::ProtectionSet::default(),)
            .expect("status")
            .status
            .landed,
        rimz::worktree::LandedVerdict::Landed,
        "the complete branch-tip snapshot proves rewritten work landed"
    );

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("worktrees"))
        .stdout(contains("1 removed"))
        .stdout(contains("removed: demo"));

    assert!(!path.exists(), "gc swept rewritten worktree");
    assert!(
        !branch_exists(&env.project_root, "demo"),
        "gc force-deleted rewritten content-landed branch"
    );
}

#[test]
fn worktree_sweep_removes_squash_landed_worktree_after_same_line_trunk_edit() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    if !git_succeeds(
        &env.project_root,
        &["merge-tree", "--write-tree", "HEAD", "HEAD"],
    ) {
        crate::common::skip("git lacks merge-tree --write-tree");
        return;
    }
    commit_file(
        &env.project_root,
        "feature.txt",
        "line 1: base\nline 2: base\n",
        "seed shared lines",
    );

    env.rimz()
        .args(["worktree", "new", "squash-demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/squash-demo");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert_eq!(marker.base_branch.as_deref(), Some("main"));

    commit_file(
        &path,
        "feature.txt",
        "line 1: branch first\nline 2: base\n",
        "branch commit one",
    );
    commit_file(
        &path,
        "feature.txt",
        "line 1: branch first\nline 2: branch second\n",
        "branch commit two",
    );

    commit_file(&env.project_root, "trunk.txt", "trunk\n", "advance trunk");

    git(&path, &["rebase", "main"]);
    let branch_tree = git_stdout(&path, &["rev-parse", "HEAD^{tree}"]);

    git(&env.project_root, &["merge", "--squash", "squash-demo"]);
    git(&env.project_root, &["commit", "-m", "squash squash-demo"]);

    commit_file(
        &env.project_root,
        "feature.txt",
        "line 1: later trunk edit\nline 2: later trunk edit\n",
        "edit same lines on trunk",
    );

    assert_eq!(
        git_stdout(&path, &["rev-list", "--count", "main..HEAD"]),
        "2",
        "rebased two-commit branch remains ahead of main by ancestry"
    );
    assert_ne!(
        git_stdout(&env.project_root, &["rev-parse", "main^{tree}"]),
        branch_tree,
        "later trunk edit moves main's tree past the squashed tip tree"
    );
    assert!(
        !git_succeeds(&path, &["merge-tree", "--write-tree", "main", "HEAD"]),
        "later same-line trunk edit defeats merge-tree absorption"
    );
    let residue = git_stdout(
        &path,
        &[
            "log",
            "--right-only",
            "--cherry-pick",
            "--no-merges",
            "--format=%H",
            "main...HEAD",
        ],
    );
    assert_eq!(
        residue.lines().count(),
        2,
        "squashed two-commit branch leaves both commits as cherry-pick residue: {residue}"
    );

    let list_output = env
        .rimz()
        .args(["worktree", "list", "--json"])
        .output()
        .expect("spawn worktree list");
    assert!(
        list_output.status.success(),
        "worktree list failed: {list_output:?}"
    );
    let list_stdout = String::from_utf8_lossy(&list_output.stdout);
    let listed: Value = serde_json::from_slice(&list_output.stdout)
        .unwrap_or_else(|err| panic!("parse worktree list json ({err}): {list_stdout}"));
    let rows = listed
        .as_array()
        .unwrap_or_else(|| panic!("expected json array: {list_stdout}"));
    assert_eq!(rows.len(), 1, "worktree list json: {list_stdout}");
    assert_eq!(
        rows[0]["name"], "squash-demo",
        "worktree list json: {list_stdout}"
    );
    assert_eq!(rows[0]["landed"], true, "worktree list json: {list_stdout}");
    assert_eq!(
        rows[0]["reasons"],
        serde_json::json!([]),
        "worktree list json: {list_stdout}"
    );

    env.rimz()
        .args(["worktree", "sweep", "--dry-run"])
        .assert()
        .success()
        .stdout(contains("sweep — would remove 1"))
        .stdout(contains("0 kept"))
        .stdout(contains("  squash-demo"))
        .stdout(contains("kept, unlanded work").not())
        .stdout(contains(
            "nothing was removed; run `rimz worktree sweep` to remove the 1",
        ));
    assert!(path.exists(), "dry run keeps squash-landed worktree");

    assert!(
        git_stdout(&path, &["log", "--format=%T", "HEAD..main"])
            .lines()
            .any(|tree| tree == branch_tree),
        "exact rebased branch-tip tree occurs in main's exclusive history"
    );

    env.rimz()
        .args(["worktree", "sweep"])
        .assert()
        .success()
        .stdout(contains("sweep — removed 1"))
        .stdout(contains("0 kept"))
        .stdout(contains("  squash-demo"))
        .stdout(contains("kept, unlanded work").not());

    assert!(
        !path.exists(),
        "worktree sweep removes squash-landed worktree"
    );
    assert!(
        !branch_exists(&env.project_root, "squash-demo"),
        "worktree sweep deletes squash-landed branch"
    );
    let removed: Vec<Value> = env
        .read_events()
        .into_iter()
        .filter(|event| event.method == "signal.emit")
        .map(|event| serde_json::from_str::<Value>(event.params.get()).unwrap())
        .filter(|event| event["name"] == "worktree.removed")
        .collect();
    assert_eq!(removed.len(), 1, "worktree.removed events: {removed:?}");
    assert_eq!(
        removed[0]["payload"]["name"], "squash-demo",
        "worktree.removed events: {removed:?}"
    );
    assert_eq!(
        removed[0]["payload"]["branch_deleted"], true,
        "worktree.removed events: {removed:?}"
    );
}

#[test]
fn gc_keeps_unlanded_worktree_whose_tip_tree_is_only_shared_history() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    if !git_succeeds(
        &env.project_root,
        &["merge-tree", "--write-tree", "HEAD", "HEAD"],
    ) {
        crate::common::skip("git lacks merge-tree --write-tree");
        return;
    }
    let shared_history_tree = git_stdout(&env.project_root, &["rev-parse", "HEAD^{tree}"]);
    commit_file(
        &env.project_root,
        "shared.txt",
        "shared\n",
        "establish branch point",
    );
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");

    commit_file(
        &path,
        "shared.txt",
        "branch scratch\n",
        "change shared file on branch",
    );
    git(&path, &["rm", "shared.txt"]);
    git(&path, &["commit", "-m", "remove shared file on branch"]);
    let branch_tree = git_stdout(&path, &["rev-parse", "HEAD^{tree}"]);
    assert_eq!(
        branch_tree, shared_history_tree,
        "the branch tip repeats a tree from shared pre-divergence history"
    );

    commit_file(
        &env.project_root,
        "shared.txt",
        "main content\n",
        "change shared file on main",
    );
    let comparison_tree = git_stdout(&env.project_root, &["rev-parse", "main^{tree}"]);
    assert_ne!(
        branch_tree, comparison_tree,
        "the current main tree must not match the branch tip"
    );
    assert!(
        !git_succeeds(&path, &["merge-tree", "--write-tree", "main", "HEAD"]),
        "the modify-delete conflict prevents merge absorption"
    );
    assert_eq!(
        git_stdout(
            &path,
            &[
                "log",
                "--right-only",
                "--cherry-pick",
                "--no-merges",
                "--format=%H",
                "main...HEAD",
            ],
        )
        .lines()
        .count(),
        2,
        "the branch retains unlanded patch residue"
    );
    assert!(
        git_stdout(&path, &["log", "--format=%T", "main"])
            .lines()
            .any(|tree| tree == branch_tree),
        "an unrestricted main scan would find the shared historical tree"
    );
    let exclusive_trees = git_stdout(&path, &["log", "--format=%T", "HEAD..main"]);
    assert!(
        exclusive_trees.lines().any(|tree| tree == comparison_tree),
        "main's tip tree is present but cannot stand in for the branch tip"
    );
    assert!(
        exclusive_trees.lines().all(|tree| tree != branch_tree),
        "the shared historical tree is absent from main's exclusive history"
    );
    assert_eq!(
        rimz::worktree::inspect(&path, &marker, &rimz::worktree::ProtectionSet::default(),)
            .expect("status")
            .status
            .landed,
        rimz::worktree::LandedVerdict::Unlanded,
        "shared pre-divergence history cannot prove branch content landed"
    );

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("kept: demo — unlanded"));

    assert!(path.exists(), "gc keeps the unlanded worktree");
    assert!(
        branch_exists(&env.project_root, "demo"),
        "gc keeps the unlanded branch"
    );
}

#[test]
fn gc_sweeps_merge_landed_worktree() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    git(
        &env.project_root,
        &["merge", "--no-ff", "demo", "-m", "merge demo"],
    );
    commit_file(&env.project_root, "trunk.txt", "trunk\n", "trunk");
    git(&path, &["merge", "--no-ff", "main", "-m", "merge main"]);
    commit_file(&env.project_root, "after.txt", "after\n", "after merge");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert_ne!(
        git_stdout(&env.project_root, &["rev-parse", "main^{tree}"]),
        git_stdout(&path, &["rev-parse", "HEAD^{tree}"]),
        "main advanced after the merge-back, so the fixture reaches the merge-tree scan"
    );
    assert_eq!(
        rimz::worktree::inspect(&path, &marker, &rimz::worktree::ProtectionSet::default(),)
            .expect("status")
            .status
            .landed,
        rimz::worktree::LandedVerdict::Landed,
        "leftover merge commits are landed when their tree already exists on main"
    );
    assert_ne!(
        git_stdout(&path, &["rev-list", "--count", "main..HEAD"]),
        "0",
        "the fixture remains ahead by ancestry"
    );

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("worktrees"))
        .stdout(contains("1 removed"))
        .stdout(contains("removed: demo"));

    assert!(!path.exists(), "gc swept merge-landed worktree");
    assert!(
        !branch_exists(&env.project_root, "demo"),
        "gc force-deleted content-landed branch"
    );
}

#[test]
fn gc_sweeps_worktree_whose_base_branch_landed_on_trunk() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    git(&env.project_root, &["branch", "feature"]);
    git(&env.project_root, &["checkout", "feature"]);
    commit_file(&env.project_root, "base.txt", "base\n", "base");
    let feature_tip = git_stdout(&env.project_root, &["rev-parse", "HEAD"]);
    git(&env.project_root, &["checkout", "main"]);
    commit_file(&env.project_root, "trunk.txt", "trunk\n", "trunk");

    env.rimz()
        .args(["worktree", "new", "demo", "--base", "feature"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert_eq!(marker.base_branch.as_deref(), Some("feature"));
    assert_eq!(marker.base_ref, feature_tip);
    commit_file(&path, "work.txt", "work\n", "work");
    let demo_tip = git_stdout(&path, &["rev-parse", "HEAD"]);

    git(&env.project_root, &["cherry-pick", feature_tip.as_str()]);
    git(&env.project_root, &["cherry-pick", demo_tip.as_str()]);
    commit_file(&env.project_root, "extra.txt", "extra\n", "extra");
    assert!(
        !git_succeeds(
            &env.project_root,
            &["merge-base", "--is-ancestor", "feature", "main"]
        ),
        "feature landed by patch, not by ancestry"
    );
    assert_ne!(
        git_stdout(&path, &["rev-list", "--count", "main..HEAD"]),
        "0",
        "the fixture remains ahead by ancestry"
    );
    assert_eq!(
        rimz::worktree::inspect(&path, &marker, &rimz::worktree::ProtectionSet::default(),)
            .expect("status")
            .status
            .landed,
        rimz::worktree::LandedVerdict::Landed,
        "worktree content is landed on trunk once its stale base branch is superseded"
    );

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("worktrees"))
        .stdout(contains("1 removed"))
        .stdout(contains("removed: demo"));

    assert!(!path.exists(), "gc swept stale-base worktree");
    assert!(
        !branch_exists(&env.project_root, "demo"),
        "gc force-deleted content-landed branch"
    );
    assert!(
        branch_exists(&env.project_root, "feature"),
        "superseded base branch remains"
    );
}

#[cfg(unix)]
#[test]
fn auto_remove_force_deletes_branch_merged_into_explicit_base() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    git(&env.project_root, &["branch", "develop"]);
    env.rimz()
        .args(["worktree", "new", "demo", "--base", "develop"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees").join("demo");
    commit_file(&path, "feature.txt", "feature\n", "feature");
    git(&env.project_root, &["fetch", ".", "demo:develop"]);
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .expect("read marker")
        .expect("marker");
    assert_eq!(marker.base_branch.as_deref(), Some("develop"));
    assert_eq!(
        rimz::worktree::inspect(&path, &marker, &rimz::worktree::ProtectionSet::default(),)
            .expect("status")
            .status
            .landed,
        rimz::worktree::LandedVerdict::Landed,
        "feature is landed on explicit base even though main lacks it"
    );

    let mut child = spawn_agent_exec_once(&env, &path, "explicit-base");
    wait_for_ready(
        &mut child,
        &env.home_root.join("explicit-base.ready"),
        &env.home_root.join("explicit-base.pid"),
    );
    let _status = wait_for_exit(&mut child, &env.home_root.join("explicit-base.pid"));

    assert!(
        path.exists(),
        "explicit-base clean quit leaves worktree for shell inspection"
    );
    assert!(
        branch_exists(&env.project_root, "demo"),
        "explicit-base clean quit keeps worktree branch"
    );

    env.rimz()
        .args(["gc", "--older-than", "1h"])
        .assert()
        .success()
        .stdout(contains("worktrees"))
        .stdout(contains("1 removed"))
        .stdout(contains("removed: demo"));

    wait_for_path_absent(&path, "explicit-base worktree removed by gc");
    assert!(
        !branch_exists(&env.project_root, "demo"),
        "gc deletes branch after proving it landed on develop"
    );
    assert!(
        branch_exists(&env.project_root, "develop"),
        "base branch remains"
    );
}

fn queue_channel_message(env: &Env, channel: &str, text: &str) -> rimz::MessageId {
    let session_id = AgentSessionId::from(format!("sess-{channel}"));
    let mut observation =
        AgentLifecycleObservation::new(Some(session_id.clone()), LifecycleSignal::Registered);
    observation.worktree_branch = Some(channel.to_owned());
    let event = EventEnvelope::agent_lifecycle(
        env.workspace_id.clone(),
        "rimz-test",
        "claude",
        "SessionStart",
        &observation,
    );
    env.store().append_event(&event).expect("append agent");
    let snapshot = env.store().snapshot_cached().expect("snapshot");
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.agent_id == session_id)
        .expect("agent");
    let message = MessageRecord::new(
        env.workspace_id.clone(),
        agent,
        text.to_owned(),
        DeliveryGate::Done,
    )
    .with_channel(Some(rimz::ids::LaneName::dashed(channel)));
    let message_id = message.message_id.clone();
    env.store()
        .queue_message(&message, "rimz-test")
        .expect("queue message");
    message_id
}

fn assert_messages_archived_without_history(env: &Env) {
    assert!(
        env.store()
            .list_messages()
            .expect("live messages")
            .is_empty()
    );
    assert!(
        env.read_events()
            .iter()
            .any(|event| event.method == "message.archived")
    );
}

fn block_message_history(env: &Env) {
    let history = env.state_path_for(&env.project_root).message_history_dir;
    std::fs::create_dir_all(history.parent().unwrap()).unwrap();
    std::fs::write(history, b"blocked").expect("replace message history directory with file");
}

fn commit_two_files(
    repo: &Path,
    message: &str,
    first_name: &str,
    first_contents: &str,
    second_name: &str,
    second_contents: &str,
) {
    std::fs::write(repo.join(first_name), first_contents).expect("write first committed file");
    std::fs::write(repo.join(second_name), second_contents).expect("write second committed file");
    git(repo, &["add", first_name, second_name]);
    git(repo, &["commit", "-m", message]);
}

#[cfg(unix)]
fn spawn_agent_exec(env: &Env, worktree: &Path, label: &str) -> Child {
    spawn_agent_exec_command(env, env.rimz(), worktree, worktree, label)
}

#[cfg(unix)]
fn spawn_agent_exec_once(env: &Env, worktree: &Path, label: &str) -> Child {
    let shim_dir = write_codex_spawn_marker_shim(env);
    let ready = env.home_root.join(format!("{label}.ready"));
    let mut cmd = env.rimz();
    cmd.args(exec_args(env, &worktree_exec_request(worktree)))
        .current_dir(worktree)
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_READY", &ready)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.spawn().expect("spawn one-shot agents exec")
}

#[cfg(unix)]
fn spawn_agent_exec_command(
    env: &Env,
    mut cmd: Command,
    worktree_arg: &Path,
    cwd: &Path,
    label: &str,
) -> Child {
    let shim_dir = write_codex_shim(env);
    let ready = env.home_root.join(format!("{label}.ready"));
    let pid_file = env.home_root.join(format!("{label}.pid"));
    cmd.args(exec_args(env, &worktree_exec_request(worktree_arg)))
        .current_dir(cwd)
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_READY", &ready)
        .env("RIMZ_TEST_AGENT_PID", &pid_file)
        .env("RIMZ_TEST_AGENT_TRAP_SIGNALS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.spawn().expect("spawn agents exec")
}

#[cfg(unix)]
fn seed_agent_launch(
    env: &Env,
    worktree: &Path,
    launch_id: &str,
    agent_name: &str,
    state: AgentLaunchState,
) {
    let workspace = env.resolve_workspace(&env.project_root);
    let kind = AgentKind::new_unchecked("codex");
    let event = EventEnvelope::agent_launched(
        workspace.workspace_id,
        workspace.session_name,
        &kind,
        AgentLaunchPayload {
            system_prompt_digest: None,
            agent_id: AgentSessionId::from(launch_id),
            launch_id: None,
            agent_name: agent_name.to_owned(),
            agent_name_explicit: false,
            launch: LaunchParams {
                profile: None,
                mode: None,

                role: None,

                model: None,

                effort: None,

                budget: None,

                team: None,

                launch_group: None,

                launch_ordinal: None,

                channel: None,

                kind_ordinal: None,
                ..LaunchParams::default()
            },
            state,
            run_id: None,
            pane_id: None,
            runtime_owner: None,
            worktree_path: Some(worktree.display().to_string()),
            worktree_branch: worktree
                .file_name()
                .and_then(|name| name.to_str())
                .map(ToOwned::to_owned),
            prompt: None,
            description: None,
        },
    );
    env.store().append_event(&event).expect("append launch");
}

#[cfg(unix)]
fn write_codex_shim(env: &Env) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let dir = env.home_root.join("agent-bin");
    std::fs::create_dir_all(&dir).expect("mkdir agent bin");
    let shim = dir.join("codex");
    std::fs::write(
        &shim,
        "#!/bin/sh\n\
         exec >/dev/null 2>/dev/null\n\
         printf '%s\\n' \"$$\" > \"$RIMZ_TEST_AGENT_PID\"\n\
         : > \"$RIMZ_TEST_AGENT_READY\"\n\
         if [ \"$RIMZ_TEST_AGENT_TRAP_SIGNALS\" = 1 ]; then\n\
           trap ':' HUP TERM\n\
         fi\n\
         while :; do\n\
           sleep 1\n\
         done\n",
    )
    .expect("write codex shim");
    let mut perms = std::fs::metadata(&shim)
        .expect("shim metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shim, perms).expect("chmod codex shim");
    dir
}

#[cfg(unix)]
fn write_codex_spawn_marker_shim(env: &Env) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let dir = env.home_root.join("agent-bin-marker");
    std::fs::create_dir_all(&dir).expect("mkdir agent marker bin");
    let shim = dir.join("codex");
    std::fs::write(
        &shim,
        "#!/bin/sh\n\
         : > \"$RIMZ_TEST_AGENT_READY\"\n",
    )
    .expect("write codex marker shim");
    let mut perms = std::fs::metadata(&shim)
        .expect("shim metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shim, perms).expect("chmod codex marker shim");
    dir
}

#[cfg(unix)]
fn wait_for_ready(child: &mut Child, path: &Path, agent_pid_file: &Path) {
    let start = Instant::now();
    let timeout = ready_timeout();
    while start.elapsed() < timeout {
        if path.exists() {
            return;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                panic!(
                    "agents exec exited with {status} before writing {}\n{}",
                    path.display(),
                    child_output(child)
                );
            }
            Ok(None) => {}
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => panic!("wait failed before {} was ready: {err}", path.display()),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    signal_child(child, nix::sys::signal::Signal::SIGKILL);
    kill_agent_pid(agent_pid_file);
    let _ = child.wait();
    panic!(
        "timed out after {timeout:?} waiting for {}\n{}",
        path.display(),
        child_output(child)
    );
}

#[cfg(unix)]
fn ready_timeout() -> Duration {
    if std::env::var_os("LLVM_PROFILE_FILE").is_some()
        || std::env::var_os("CARGO_LLVM_COV").is_some()
    {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(5)
    }
}

#[cfg(unix)]
fn child_output(child: &mut Child) -> String {
    let mut stdout = String::new();
    if let Some(pipe) = child.stdout.as_mut() {
        let _ = pipe.read_to_string(&mut stdout);
    }
    let mut stderr = String::new();
    if let Some(pipe) = child.stderr.as_mut() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    format!("stdout:\n{stdout}\nstderr:\n{stderr}")
}

#[cfg(unix)]
fn signal_child(child: &Child, signal: nix::sys::signal::Signal) {
    signal_pid(child.id() as i32, signal);
}

#[cfg(unix)]
fn signal_pid(pid: i32, signal: nix::sys::signal::Signal) {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), signal).expect("signal pid");
}

#[cfg(unix)]
fn wait_for_exit(child: &mut Child, agent_pid_file: &Path) -> ExitStatus {
    let start = Instant::now();
    // Signal-driven exits run the worktree cleanup inspection (git status,
    // marker reads) first; a generous ceiling only bites on a real hang.
    while start.elapsed() < Duration::from_secs(30) {
        match child.try_wait() {
            Ok(Some(status)) => return status,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => panic!("wait failed: {err}"),
        }
    }
    signal_child(child, nix::sys::signal::Signal::SIGKILL);
    kill_agent_pid(agent_pid_file);
    let _ = child.wait();
    panic!("timed out waiting for agents exec to exit");
}

#[cfg(unix)]
fn wait_for_path_absent(path: &Path, message: &str) {
    let start = Instant::now();
    let timeout = ready_timeout();
    while start.elapsed() < timeout {
        if !path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{message}: {}", path.display());
}

#[cfg(unix)]
fn kill_agent_pid(agent_pid_file: &Path) {
    if let Ok(raw) = std::fs::read_to_string(agent_pid_file)
        && let Ok(pid) = raw.trim().parse::<i32>()
    {
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

#[cfg(unix)]
fn branch_exists(repo: &Path, branch: &str) -> bool {
    !git_stdout(repo, &["branch", "--list", branch])
        .trim()
        .is_empty()
}

#[test]
fn entry_read_combines_git_history_activity_and_takeover_occupancy() {
    use jiff::Timestamp;
    use rimz::harness::worktree_entry;
    use rimz::ids::{MuxName, PaneId};
    use rimz::pane::{PaneRef, RuntimeOwner, RuntimeOwnerKind};
    use rimz::store::snapshot::SidebarSnapshot;

    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    env.rimz()
        .args(["worktree", "new", "demo"])
        .assert()
        .success();
    let path = env.home_root.join("project-worktrees/demo");
    let marker = rimz::worktree::read_marker_for_worktree(&path)
        .unwrap()
        .unwrap();
    let mut row = rimz::testkit::agent_state(
        "claude",
        "entry-agent",
        Timestamp::from_second(100).unwrap(),
    );
    row.worktree_path = Some(path.join("src").display().to_string());
    row.pane = Some(PaneRef::from_id(PaneId::from_parts(MuxName::Tmux, "%3")));
    let mut ended = row.clone();
    ended.ended_at = Some(Timestamp::from_second(200).unwrap());
    ended.last_activity = Timestamp::from_second(200).unwrap();
    let mut outside = row.clone();
    outside.worktree_path = Some(env.project_root.display().to_string());
    outside.last_activity = Timestamp::from_second(300).unwrap();
    let mut dead = row.clone();
    dead.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "dead",
        u32::MAX,
        None,
    ));
    let cases = [
        vec![],
        vec![ended.clone()],
        vec![outside.clone()],
        vec![dead],
        vec![row.clone()],
    ];
    let occupied = cases.map(|alive| {
        let snapshot =
            SidebarSnapshot::build_with_agents(env.workspace_id.clone(), alive, Timestamp::now());
        worktree_entry::occupied(&path, &env.project_root, &snapshot).unwrap()
    });
    let facts = [vec![ended.clone(), outside.clone()], vec![]].map(|audit| {
        let entry = worktree_entry::read(&path, &marker, &audit).unwrap();
        (
            entry.last_activity,
            entry.created_at,
            entry.status.changed_files,
        )
    });
    let expected_facts =
        [Some(ended.last_activity), None].map(|activity| (activity, marker.created_at, 0));
    let nested = rimz::worktree::create(
        &env.project_root,
        &rimz::config::WorktreeConfig {
            dir: path.join(".nested").display().to_string(),
            ..Default::default()
        },
        Some("nested"),
        None,
        None,
        false,
        rimz::worktree::LaunchBase::Configured,
    )
    .unwrap();
    row.worktree_path = Some(nested.marker.worktree_path.display().to_string());
    let snapshot =
        SidebarSnapshot::build_with_agents(env.workspace_id.clone(), vec![row], Timestamp::now());
    let nested_occupied = worktree_entry::occupied(&path, &env.project_root, &snapshot).unwrap();
    assert_eq!(
        (occupied, facts, nested_occupied),
        ([false, false, false, false, true], expected_facts, false)
    );
}

#[test]
fn worktree_status_reads_pr_ci_ownership_dirty_and_branch_mismatch() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    git(
        repo,
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    );
    env.record(repo);

    env.rimz()
        .args(["worktree", "new", "feat"])
        .assert()
        .success();
    let feat = env
        .home_root
        .join("project-worktrees/feat")
        .canonicalize()
        .unwrap();
    let repo_canon = repo.canonicalize().unwrap();
    let feat_head = git_stdout(&feat, &["rev-parse", "HEAD"]);
    let main_head = git_stdout(repo, &["rev-parse", "HEAD"]);
    let feat_key = feat.to_string_lossy().to_string();
    let repo_key = repo_canon.to_string_lossy().to_string();

    let runtime = env.runtime_paths();
    let pr_state_path = runtime.lane_path("pr-state.json");
    std::fs::create_dir_all(pr_state_path.parent().unwrap()).unwrap();
    std::fs::write(
        &pr_state_path,
        serde_json::json!({
            "states": {
                feat_key.clone(): {
                    "branch": "feat",
                    "state": "open",
                    "number": 42,
                    "url": "https://github.com/org/repo/pull/42",
                    "ci": "passing",
                    "ci_sha": feat_head,
                    "open": {
                        "head": feat_head,
                        "base": "main",
                        "behind_by": 1,
                        "mergeability": {"state": "mergeable", "head": feat_head},
                        "auto_merge": true,
                        "review": "none",
                        "queue": {"state": "queued", "at": "2026-10-03T12:28:46Z"},
                    },
                    "stack": {
                        "below": [{"number": 41, "url": "https://github.com/org/repo/pull/41"}],
                        "above": [[{"number": 43, "url": "https://github.com/org/repo/pull/43"}]],
                    },
                }
            },
            "branch_ci": {
                repo_key.clone(): "passing",
            },
            "branch_ci_sha": {
                repo_key.clone(): main_head,
            },
            "path_repos": {
                feat_key.clone(): "gh:github.com:org/repo",
                repo_key.clone(): "gh:github.com:org/repo",
            },
            "repos": {
                "gh:github.com:org/repo": {
                    "refreshed_at_ms": 1_700_000_000_000_u64,
                    "ok": true,
                    "consecutive_failures": 0,
                    "last_ok_at_ms": 1_700_000_000_000_u64,
                }
            },
            "target_seen": {
                feat_key: {"branch": "feat"},
                repo_key: {"branch": "main"},
            },
        })
        .to_string(),
    )
    .unwrap();

    // Owned worktree JSON reading.
    let output = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["checkout"]["path"], feat.to_string_lossy().as_ref());
    assert_eq!(json["checkout"]["branch"], "feat");
    assert_eq!(json["checkout"]["head"], feat_head);
    assert_eq!(json["checkout"]["owned"], true);
    assert_eq!(json["checkout"]["dirty"], false);
    assert_eq!(json["forge"]["kind"], "github");
    assert_eq!(json["forge"]["host"], "github.com");
    assert_eq!(json["forge"]["repo"], "org/repo");
    assert_eq!(json["forge"]["cli"], "gh");
    assert!(json.get("forge_missing").is_none());
    assert_eq!(json["pr"]["number"], 42);
    assert_eq!(json["pr"]["state"], "open");
    assert_eq!(json["pr"]["base"], "main");
    assert_eq!(json["pr"]["head"], feat_head);
    assert_eq!(json["pr"]["review"], "none");
    assert_eq!(json["pr"]["mergeable"], "mergeable");
    assert_eq!(json["pr"]["behind_by"], 1);
    assert_eq!(json["pr"]["auto_merge"], true);
    assert_eq!(json["pr"]["queue"]["state"], "queued");
    assert_eq!(json["pr"]["stack"]["below"][0]["number"], 41);
    assert_eq!(json["pr"]["stack"]["above"][0][0]["number"], 43);
    assert_eq!(json["ci"]["state"], "passing");
    assert_eq!(json["ci"]["sha"], feat_head);
    assert_eq!(json["ci"]["current"], true);
    assert_eq!(json["freshness"]["state"], "read");
    assert!(json["freshness"].get("reason").is_none());
    assert_eq!(json["freshness"]["read_at"], "2023-11-14T22:13:20Z");
    assert_eq!(json["freshness"]["last_failure"], Value::Null);

    // Human output is one short line with branch, PR, and CI.
    let human = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(human.status.success());
    let human_text = String::from_utf8(human.stdout).unwrap();
    assert_eq!(human_text.lines().count(), 1, "{human_text}");
    assert!(human_text.contains("feat"), "{human_text}");
    assert!(human_text.contains("PR #42 open"), "{human_text}");
    assert!(human_text.contains("CI passing"), "{human_text}");

    // Dirty tree flips checkout.dirty.
    std::fs::write(feat.join("untracked.txt"), "dirty\n").unwrap();
    let dirty_out = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(dirty_out.status.success());
    let dirty_json: Value = serde_json::from_slice(&dirty_out.stdout).unwrap();
    assert_eq!(dirty_json["checkout"]["dirty"], true);

    // Main checkout (default PATH = .) is not owned, has no PR, and reads branch_ci.
    let main_out = env
        .rimz()
        .args(["worktree", "status", "--json"])
        .output()
        .unwrap();
    assert!(main_out.status.success());
    let main_json: Value = serde_json::from_slice(&main_out.stdout).unwrap();
    assert_eq!(main_json["checkout"]["owned"], false);
    assert_eq!(main_json["pr"], Value::Null);
    assert_eq!(main_json["ci"]["state"], "passing");
    assert_eq!(main_json["ci"]["sha"], main_head);
    assert_eq!(main_json["ci"]["current"], true);
    assert_eq!(main_json["freshness"]["state"], "read");

    // Switching branch without re-probing makes the cached reading unread (branch-changed).
    git(&feat, &["checkout", "-b", "other"]);
    let switched_out = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(switched_out.status.success());
    let switched_json: Value = serde_json::from_slice(&switched_out.stdout).unwrap();
    assert_eq!(switched_json["checkout"]["branch"], "other");
    assert_eq!(switched_json["pr"], Value::Null);
    assert_eq!(switched_json["ci"], Value::Null);
    assert_eq!(switched_json["freshness"]["state"], "unread");
    assert_eq!(switched_json["freshness"]["reason"], "branch-changed");
    assert_eq!(switched_json["freshness"]["read_at"], Value::Null);
    let switched_human = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(switched_human.status.success());
    let switched_human_text = String::from_utf8(switched_human.stdout).unwrap();
    assert!(
        switched_human_text.contains("unread (branch changed)"),
        "{switched_human_text}"
    );

    // Detaching HEAD inside a room reports unread with reason "detached" rather than
    // "branch-changed".
    git(&feat, &["checkout", "--detach", "HEAD"]);
    let detached_out = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(detached_out.status.success());
    let detached_json: Value = serde_json::from_slice(&detached_out.stdout).unwrap();
    assert_eq!(detached_json["checkout"]["branch"], Value::Null);
    assert_eq!(detached_json["pr"], Value::Null);
    assert_eq!(detached_json["ci"], Value::Null);
    assert_eq!(detached_json["freshness"]["state"], "unread");
    assert_eq!(detached_json["freshness"]["reason"], "detached");
    assert_eq!(detached_json["freshness"]["read_at"], Value::Null);
    assert_eq!(detached_json["freshness"]["last_failure"], Value::Null);
    let detached_human = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(detached_human.status.success());
    let detached_human_text = String::from_utf8(detached_human.stdout).unwrap();
    assert!(
        detached_human_text.contains("detached")
            && detached_human_text.contains("unread (detached)"),
        "{detached_human_text}"
    );
}

#[test]
fn worktree_status_handles_no_room_detached_head_missing_forge_non_repo_cwd_and_invalid_path() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    git(
        repo,
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    );
    let head = git_stdout(repo, &["rev-parse", "HEAD"]);

    // No room record: forge identity is still read live; pr/ci are null and no store is created.
    let no_room = env
        .rimz()
        .args(["worktree", "status", "--json"])
        .output()
        .unwrap();
    assert!(
        no_room.status.success(),
        "{}",
        String::from_utf8_lossy(&no_room.stderr)
    );
    let no_room_json: Value = serde_json::from_slice(&no_room.stdout).unwrap();
    assert_eq!(no_room_json["forge"]["kind"], "github");
    assert_eq!(no_room_json["forge"]["repo"], "org/repo");
    assert_eq!(no_room_json["pr"], Value::Null);
    assert_eq!(no_room_json["ci"], Value::Null);
    assert_eq!(no_room_json["freshness"]["state"], "unread");
    assert_eq!(no_room_json["freshness"]["reason"], "no-room");
    assert!(
        !env.state_path_for(repo).workspace_record.exists(),
        "status must never create a workspace record"
    );

    // PATH given from a non-repo cwd still resolves and inspects the checkout.
    let outside = env.home_root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let from_outside = env
        .rimz()
        .current_dir(&outside)
        .args(["worktree", "status", repo.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        from_outside.status.success(),
        "{}",
        String::from_utf8_lossy(&from_outside.stderr)
    );
    let from_outside_json: Value = serde_json::from_slice(&from_outside.stdout).unwrap();
    assert_eq!(
        from_outside_json["checkout"]["path"],
        repo.canonicalize().unwrap().to_string_lossy().as_ref()
    );
    assert_eq!(from_outside_json["forge"]["repo"], "org/repo");

    // Detached HEAD keeps forge identity and reports branch=null.
    git(repo, &["checkout", "--detach", "HEAD"]);
    let detached = env
        .rimz()
        .args(["worktree", "status", "--json"])
        .output()
        .unwrap();
    assert!(detached.status.success());
    let detached_json: Value = serde_json::from_slice(&detached.stdout).unwrap();
    assert_eq!(detached_json["checkout"]["branch"], Value::Null);
    assert_eq!(detached_json["checkout"]["head"], head);
    assert_eq!(detached_json["forge"]["kind"], "github");
    assert_eq!(detached_json["forge"]["repo"], "org/repo");
    assert_eq!(detached_json["freshness"]["reason"], "no-room");

    // No origin gives forge=null, forge_missing="no-origin", freshness.reason="no-forge".
    git(repo, &["remote", "remove", "origin"]);
    let no_origin = env
        .rimz()
        .args(["worktree", "status", "--json"])
        .output()
        .unwrap();
    assert!(no_origin.status.success());
    let no_origin_json: Value = serde_json::from_slice(&no_origin.stdout).unwrap();
    assert_eq!(no_origin_json["forge"], Value::Null);
    assert_eq!(no_origin_json["forge_missing"], "no-origin");
    assert_eq!(no_origin_json["freshness"]["reason"], "no-forge");
    let no_origin_human = env.rimz().args(["worktree", "status"]).output().unwrap();
    assert!(no_origin_human.status.success());
    let no_origin_human_text = String::from_utf8(no_origin_human.stdout).unwrap();
    assert!(
        no_origin_human_text.contains("unread (no origin)"),
        "{no_origin_human_text}"
    );

    // Unsupported host gives forge=null, forge_missing="unsupported-host".
    git(
        repo,
        &["remote", "add", "origin", "https://gitlab.com/org/repo.git"],
    );
    let unsupported = env
        .rimz()
        .args(["worktree", "status", "--json"])
        .output()
        .unwrap();
    assert!(unsupported.status.success());
    let unsupported_json: Value = serde_json::from_slice(&unsupported.stdout).unwrap();
    assert_eq!(unsupported_json["forge"], Value::Null);
    assert_eq!(unsupported_json["forge_missing"], "unsupported-host");
    assert_eq!(unsupported_json["freshness"]["reason"], "no-forge");

    // Non-checkout PATH (plain dir and nonexistent path) errors naming the path.
    env.rimz()
        .current_dir(&outside)
        .args(["worktree", "status", outside.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(contains(outside.to_string_lossy().as_ref()));
    let missing = env.home_root.join("does-not-exist");
    env.rimz()
        .current_dir(&outside)
        .args(["worktree", "status", missing.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(contains(missing.to_string_lossy().as_ref()));
}

#[test]
fn worktree_status_prefers_pinned_directory_room_for_nested_checkout() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    let dir_room = env.home_root.join("dir-room");
    let nested = dir_room.join("nested-repo");
    std::fs::create_dir_all(&nested).unwrap();
    init_repo(&nested);
    git(
        &nested,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/org/nested.git",
        ],
    );
    env.record(&dir_room);

    let dir_room_ws = env.resolve_workspace(&dir_room);
    let dir_store = env.store_for(&dir_room);
    let nested_canon = nested.canonicalize().unwrap();
    let nested_head = git_stdout(&nested, &["rev-parse", "HEAD"]);
    let nested_key = nested_canon.to_string_lossy().to_string();
    let pr_state_path = dir_store.runtime_paths().lane_path("pr-state.json");
    std::fs::create_dir_all(pr_state_path.parent().unwrap()).unwrap();
    std::fs::write(
        &pr_state_path,
        serde_json::json!({
            "branch_ci": { nested_key.clone(): "passing" },
            "branch_ci_sha": { nested_key.clone(): nested_head },
            "path_repos": { nested_key: "gh:github.com:org/nested" },
            "repos": {
                "gh:github.com:org/nested": {
                    "refreshed_at_ms": 1_700_000_000_000_u64,
                    "ok": true,
                    "consecutive_failures": 0,
                    "last_ok_at_ms": 1_700_000_000_000_u64,
                }
            },
        })
        .to_string(),
    )
    .unwrap();

    // Pinned inside the directory room: reads its cache.
    let pinned = env
        .rimz()
        .current_dir(&dir_room)
        .env(
            rimz::workspace::ENV_WORKSPACE_ID,
            dir_room_ws.workspace_id.as_str(),
        )
        .env(rimz::workspace::ENV_PROJECT_ROOT, &dir_room_ws.project_root)
        .args(["worktree", "status", nested.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        pinned.status.success(),
        "{}",
        String::from_utf8_lossy(&pinned.stderr)
    );
    let pinned_json: Value = serde_json::from_slice(&pinned.stdout).unwrap();
    assert_eq!(pinned_json["freshness"]["state"], "read");
    assert_eq!(pinned_json["ci"]["state"], "passing");
    assert_eq!(pinned_json["ci"]["current"], true);

    // Without the pin: static resolution names nested's own repo room, which has no record.
    let unpinned = env
        .rimz()
        .current_dir(&dir_room)
        .args(["worktree", "status", nested.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(unpinned.status.success());
    let unpinned_json: Value = serde_json::from_slice(&unpinned.stdout).unwrap();
    assert_eq!(unpinned_json["freshness"]["state"], "unread");
    assert_eq!(unpinned_json["freshness"]["reason"], "no-room");
}

#[cfg(unix)]
#[test]
fn worktree_status_fresh_refuses_without_room_and_skips_forge_when_none() {
    if git_missing() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    git(
        repo,
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    );

    // Sentinel gh shim that logs every invocation; none of the cases below may invoke it.
    let shim_dir = env.home_root.join("fresh-sentinel-bin");
    std::fs::create_dir_all(&shim_dir).unwrap();
    let log_path = env.home_root.join("gh-calls.log");
    let gh_shim = shim_dir.join("gh");
    std::fs::write(
        &gh_shim,
        format!(
            "#!/bin/sh\nprintf 'called\\n' >> '{}'\nexit 99\n",
            log_path.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh_shim, std::fs::Permissions::from_mode(0o755)).unwrap();

    // No room record: `--fresh` refuses naming the room fix and creates no workspace record.
    let no_room = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", "--fresh"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&no_room.stderr);
    assert!(!no_room.status.success(), "expected refusal, got success");
    assert!(
        stderr.contains("no room") && stderr.contains("--fresh"),
        "expected refusal naming no room and --fresh, got: {stderr}"
    );
    assert!(
        !env.state_path_for(repo).workspace_record.exists(),
        "`--fresh` refusal must not create a workspace record"
    );
    assert!(!log_path.exists(), "no-room refusal must not invoke gh");

    // Record the room, then verify detached HEAD, no origin, and unsupported host print the plain
    // reading, exit 0, write no PR cache, and invoke no forge CLI.
    env.record(repo);
    let pr_state_path = env
        .store_for(repo)
        .runtime_paths()
        .lane_path("pr-state.json");

    git(repo, &["checkout", "--detach", "HEAD"]);
    let detached = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", "--fresh", "--json"])
        .output()
        .unwrap();
    assert!(
        detached.status.success(),
        "{}",
        String::from_utf8_lossy(&detached.stderr)
    );
    let detached_json: Value = serde_json::from_slice(&detached.stdout).unwrap();
    assert_eq!(detached_json["checkout"]["branch"], Value::Null);
    assert_eq!(detached_json["freshness"]["state"], "unread");
    assert!(!pr_state_path.exists(), "detached HEAD must write no cache");

    git(repo, &["checkout", "main"]);
    git(repo, &["remote", "remove", "origin"]);
    let no_origin = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", "--fresh", "--json"])
        .output()
        .unwrap();
    assert!(
        no_origin.status.success(),
        "{}",
        String::from_utf8_lossy(&no_origin.stderr)
    );
    let no_origin_json: Value = serde_json::from_slice(&no_origin.stdout).unwrap();
    assert_eq!(no_origin_json["forge"], Value::Null);
    assert_eq!(no_origin_json["forge_missing"], "no-origin");
    assert_eq!(no_origin_json["freshness"]["reason"], "no-forge");
    assert!(!pr_state_path.exists(), "no-origin must write no cache");

    git(
        repo,
        &["remote", "add", "origin", "https://gitlab.com/org/repo.git"],
    );
    let unsupported = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", "--fresh", "--json"])
        .output()
        .unwrap();
    assert!(
        unsupported.status.success(),
        "{}",
        String::from_utf8_lossy(&unsupported.stderr)
    );
    let unsupported_json: Value = serde_json::from_slice(&unsupported.stdout).unwrap();
    assert_eq!(unsupported_json["forge"], Value::Null);
    assert_eq!(unsupported_json["forge_missing"], "unsupported-host");
    assert_eq!(unsupported_json["freshness"]["reason"], "no-forge");
    assert!(
        !pr_state_path.exists(),
        "unsupported host must write no cache"
    );
    assert!(
        !log_path.exists(),
        "detached/no-forge `--fresh` must not invoke gh"
    );
}

#[cfg(unix)]
#[test]
fn worktree_status_fresh_probes_stub_gh_preserves_siblings_and_reports_failures() {
    if git_missing() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    git(
        repo,
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    );
    env.record(repo);

    env.rimz()
        .args(["worktree", "new", "feat"])
        .assert()
        .success();
    env.rimz()
        .args(["worktree", "new", "sib"])
        .assert()
        .success();
    let feat = env
        .home_root
        .join("project-worktrees/feat")
        .canonicalize()
        .unwrap();
    let sib = env
        .home_root
        .join("project-worktrees/sib")
        .canonicalize()
        .unwrap();
    commit_file(&feat, "feat.txt", "feat\n", "feat commit");
    commit_file(&sib, "sib.txt", "sib\n", "sib commit");
    let feat_head = git_stdout(&feat, &["rev-parse", "HEAD"]);
    let sib_head = git_stdout(&sib, &["rev-parse", "HEAD"]);
    let main_head = git_stdout(repo, &["rev-parse", "HEAD"]);
    let sib_key = sib.to_string_lossy().to_string();

    // Seed `pr-state.json` with a cached sibling (`sib`) and leave `diff-stats.json` and
    // `lanes/snapshot.json` absent (thin base).
    let store = env.store_for(repo);
    let runtime = store.runtime_paths();
    let pr_state_path = runtime.lane_path("pr-state.json");
    std::fs::create_dir_all(pr_state_path.parent().unwrap()).unwrap();
    std::fs::write(
        &pr_state_path,
        serde_json::json!({
            "states": {
                sib_key.clone(): {
                    "branch": "sib",
                    "state": "open",
                    "number": 99,
                    "url": "https://github.com/org/repo/pull/99",
                    "ci": "passing",
                    "ci_sha": sib_head,
                }
            },
            "branch_ci": {},
            "path_repos": {
                sib_key.clone(): "gh:github.com:org/repo",
            },
            "repos": {
                "gh:github.com:org/repo": {
                    "refreshed_at_ms": 1_700_000_000_000_u64,
                    "ok": true,
                    "consecutive_failures": 0,
                    "last_ok_at_ms": 1_700_000_000_000_u64,
                }
            },
            "target_seen": {
                sib_key.clone(): {"branch": "sib"},
            },
        })
        .to_string(),
    )
    .unwrap();

    // Configurable stub `gh` that logs invocations and replays fixture body + exit code.
    let shim_dir = env.home_root.join("fresh-gh-bin");
    std::fs::create_dir_all(&shim_dir).unwrap();
    let log_path = env.home_root.join("fresh-gh-calls.log");
    let body_path = env.home_root.join("fresh-gh-body.json");
    let exit_path = env.home_root.join("fresh-gh-exit.txt");
    let gh_shim = shim_dir.join("gh");
    std::fs::write(
        &gh_shim,
        format!(
            "#!/bin/sh\nprintf 'call\\n' >> '{}'\ncode=$(cat '{}')\ncat '{}'\nexit \"$code\"\n",
            log_path.display(),
            exit_path.display(),
            body_path.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh_shim, std::fs::Permissions::from_mode(0o755)).unwrap();

    let call_count = || -> usize {
        std::fs::read_to_string(&log_path)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    };

    // 1. Without `--fresh`, stub `gh` is never invoked and `feat` stays unread.
    std::fs::write(&exit_path, "0").unwrap();
    std::fs::write(&body_path, "{}").unwrap();
    let plain = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", feat.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(plain.status.success());
    let plain_json: Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert_eq!(plain_json["freshness"]["state"], "unread");
    assert_eq!(plain_json["freshness"]["reason"], "not-probed");
    assert_eq!(call_count(), 0, "plain status must not fork gh");

    // 2. `--fresh` on `feat`: probes `feat` (pr0/sha0) and preserves cached sibling `sib`
    //    (pr1/sha1)
    // even with no `diff-stats.json` and no `lanes/snapshot.json`.
    let feat_pass_body = serde_json::json!({
        "data": {
            "repository": {
                "open": {
                    "nodes": [
                        {"number": 42, "headRefName": "feat", "baseRefName": "main", "isCrossRepository": false},
                        {"number": 99, "headRefName": "sib", "baseRefName": "main", "isCrossRepository": false}
                    ]
                },
                "pr0": {
                    "nodes": [{
                        "number": 42,
                        "state": "OPEN",
                        "isCrossRepository": false,
                        "statusCheckRollup": {"state": "SUCCESS", "commit": {"oid": feat_head}}
                    }]
                },
                "facts0": {
                    "nodes": [{
                        "number": 42,
                        "headRefOid": feat_head,
                        "mergeable": "MERGEABLE",
                        "isCrossRepository": false,
                        "isDraft": false,
                        "reviewDecision": "APPROVED",
                        "baseRef": {"name": "main", "compare": {"behindBy": 0}},
                        "mergeQueueEntry": null,
                        "autoMergeRequest": null,
                        "timelineItems": {"nodes": []}
                    }]
                },
                "pr1": {
                    "nodes": [{
                        "number": 99,
                        "state": "OPEN",
                        "isCrossRepository": false,
                        "statusCheckRollup": {"state": "SUCCESS", "commit": {"oid": sib_head}}
                    }]
                },
                "facts1": {
                    "nodes": [{
                        "number": 99,
                        "headRefOid": sib_head,
                        "mergeable": "MERGEABLE",
                        "isCrossRepository": false,
                        "isDraft": false,
                        "reviewDecision": null,
                        "baseRef": {"name": "main", "compare": {"behindBy": 0}},
                        "mergeQueueEntry": null,
                        "autoMergeRequest": null,
                        "timelineItems": {"nodes": []}
                    }]
                },
                "sha0": {"oid": feat_head, "statusCheckRollup": {"state": "SUCCESS"}},
                "sha1": {"oid": sib_head, "statusCheckRollup": {"state": "SUCCESS"}}
            }
        }
    });
    std::fs::write(&body_path, feat_pass_body.to_string()).unwrap();
    let fresh_feat = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args([
            "worktree",
            "status",
            feat.to_str().unwrap(),
            "--fresh",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        fresh_feat.status.success(),
        "{}",
        String::from_utf8_lossy(&fresh_feat.stderr)
    );
    assert_eq!(call_count(), 1, "`--fresh` must invoke gh once");
    let fresh_feat_json: Value = serde_json::from_slice(&fresh_feat.stdout).unwrap();
    assert_eq!(fresh_feat_json["freshness"]["state"], "read");
    assert_eq!(fresh_feat_json["freshness"]["last_failure"], Value::Null);
    assert_eq!(fresh_feat_json["pr"]["number"], 42);
    assert_eq!(fresh_feat_json["pr"]["state"], "open");
    assert_eq!(fresh_feat_json["pr"]["base"], "main");
    assert_eq!(fresh_feat_json["pr"]["head"], feat_head);
    assert_eq!(fresh_feat_json["pr"]["review"], "approved");
    assert_eq!(fresh_feat_json["ci"]["state"], "passing");
    assert_eq!(fresh_feat_json["ci"]["sha"], feat_head);
    assert_eq!(fresh_feat_json["ci"]["current"], true);

    // Sibling `sib` stayed cached and readable without another forge call.
    let sib_status = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", sib.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(sib_status.status.success());
    let sib_json: Value = serde_json::from_slice(&sib_status.stdout).unwrap();
    assert_eq!(sib_json["freshness"]["state"], "read", "{sib_json}");
    assert_eq!(sib_json["pr"]["number"], 99);
    assert_eq!(call_count(), 1);

    // 3. `--fresh` on the main checkout inside TTL still probes (forced due), resolves trunk + head
    // without `diff-stats.json`, and reports commit CI on `main`.
    let main_pass_body = serde_json::json!({
        "data": {
            "repository": {
                "open": {
                    "nodes": [
                        {"number": 42, "headRefName": "feat", "baseRefName": "main", "isCrossRepository": false},
                        {"number": 99, "headRefName": "sib", "baseRefName": "main", "isCrossRepository": false}
                    ]
                },
                "pr0": {
                    "nodes": [{
                        "number": 42,
                        "state": "OPEN",
                        "isCrossRepository": false,
                        "statusCheckRollup": {"state": "SUCCESS", "commit": {"oid": feat_head}}
                    }]
                },
                "facts0": {"nodes": []},
                "pr1": {
                    "nodes": [{
                        "number": 99,
                        "state": "OPEN",
                        "isCrossRepository": false,
                        "statusCheckRollup": {"state": "SUCCESS", "commit": {"oid": sib_head}}
                    }]
                },
                "facts1": {"nodes": []},
                "sha0": {"oid": main_head, "statusCheckRollup": {"state": "SUCCESS"}},
                "sha1": {"oid": feat_head, "statusCheckRollup": {"state": "SUCCESS"}},
                "sha2": {"oid": sib_head, "statusCheckRollup": {"state": "SUCCESS"}}
            }
        }
    });
    std::fs::write(&body_path, main_pass_body.to_string()).unwrap();
    let fresh_main = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", "--fresh", "--json"])
        .output()
        .unwrap();
    assert!(
        fresh_main.status.success(),
        "{}",
        String::from_utf8_lossy(&fresh_main.stderr)
    );
    assert_eq!(call_count(), 2, "`--fresh` inside TTL must still probe");
    let fresh_main_json: Value = serde_json::from_slice(&fresh_main.stdout).unwrap();
    assert_eq!(fresh_main_json["freshness"]["state"], "read");
    assert_eq!(fresh_main_json["pr"], Value::Null);
    assert_eq!(fresh_main_json["ci"]["state"], "passing");
    assert_eq!(fresh_main_json["ci"]["sha"], main_head);
    assert_eq!(fresh_main_json["ci"]["current"], true);

    // 4. Auth failure (gh exit 4) during `--fresh` still prints the reading and exits 0 with
    // `freshness.last_failure.reason == "auth"`.
    std::fs::write(&exit_path, "4").unwrap();
    std::fs::write(&body_path, "").unwrap();
    let failed_probe = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args([
            "worktree",
            "status",
            feat.to_str().unwrap(),
            "--fresh",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        failed_probe.status.success(),
        "probe failure must still exit 0, stderr: {}",
        String::from_utf8_lossy(&failed_probe.stderr)
    );
    assert_eq!(call_count(), 3);
    let failed_json: Value = serde_json::from_slice(&failed_probe.stdout).unwrap();
    assert_eq!(failed_json["freshness"]["state"], "read");
    assert_eq!(failed_json["pr"]["number"], 42);
    assert_eq!(failed_json["freshness"]["last_failure"]["reason"], "auth");

    // 5. Unopenable `pr-state.lock` (directory at lock path -> EISDIR) fails naming the lock and
    // retry, writes nothing, and never invokes gh.
    let cache_before = std::fs::read(&pr_state_path).unwrap();
    let lock_path = runtime.lock_path("pr-state.lock");
    let _ = std::fs::remove_file(&lock_path);
    std::fs::create_dir_all(&lock_path).unwrap();
    let locked = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args([
            "worktree",
            "status",
            feat.to_str().unwrap(),
            "--fresh",
            "--json",
        ])
        .output()
        .unwrap();
    let lock_stderr = String::from_utf8_lossy(&locked.stderr);
    assert!(!locked.status.success(), "lock error must exit nonzero");
    assert!(
        lock_stderr.contains("pr-state.lock") && lock_stderr.contains("retry"),
        "lock error must name the lock and retry, got: {lock_stderr}"
    );
    assert_eq!(call_count(), 3, "lock error must not invoke gh");
    assert_eq!(
        std::fs::read(&pr_state_path).unwrap(),
        cache_before,
        "lock error must not modify pr-state.json"
    );
}

#[test]
fn worktree_status_skips_index_rewrite_reads_same_named_tag_branch_and_mid_rebase_pr() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    git(
        repo,
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    );
    env.record(repo);

    // 1. B3: stat-dirty index (rewritten tracked file with same content and older mtime) must not
    //    be rewritten by `rimz worktree status`.
    commit_file(repo, "tracked.txt", "same\n", "tracked");
    let index_path = repo.join(".git/index");
    let index_before = std::fs::read(&index_path).unwrap();
    std::fs::write(repo.join("tracked.txt"), "same\n").unwrap();
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_577_836_800);
    std::fs::File::options()
        .write(true)
        .open(repo.join("tracked.txt"))
        .unwrap()
        .set_modified(past)
        .unwrap();

    let stat_out = env
        .rimz()
        .args(["worktree", "status", "--json"])
        .output()
        .unwrap();
    assert!(
        stat_out.status.success(),
        "{}",
        String::from_utf8_lossy(&stat_out.stderr)
    );
    assert_eq!(
        std::fs::read(&index_path).unwrap(),
        index_before,
        "status must run git with --no-optional-locks and leave .git/index untouched"
    );

    // 2. A1: branch and tag with the same name must report the plain branch name, not `heads/v1`.
    git(repo, &["checkout", "-b", "v1"]);
    git(repo, &["tag", "v1"]);
    let repo_canon = repo.canonicalize().unwrap();
    let repo_key = repo_canon.to_string_lossy().to_string();
    let head = git_stdout(repo, &["rev-parse", "HEAD"]);
    let pr_state_path = env.runtime_paths().lane_path("pr-state.json");
    std::fs::create_dir_all(pr_state_path.parent().unwrap()).unwrap();
    std::fs::write(
        &pr_state_path,
        serde_json::json!({
            "states": {
                repo_key.clone(): {
                    "branch": "v1",
                    "state": "open",
                    "number": 11,
                    "url": "https://github.com/org/repo/pull/11",
                    "ci": "passing",
                    "ci_sha": head,
                }
            },
            "branch_ci": {},
            "path_repos": { repo_key.clone(): "gh:github.com:org/repo" },
            "repos": {
                "gh:github.com:org/repo": {
                    "refreshed_at_ms": 1_700_000_000_000_u64,
                    "ok": true,
                    "consecutive_failures": 0,
                    "last_ok_at_ms": 1_700_000_000_000_u64,
                }
            },
            "target_seen": { repo_key.clone(): {"branch": "v1"} },
        })
        .to_string(),
    )
    .unwrap();
    let tag_out = env
        .rimz()
        .args(["worktree", "status", "--json"])
        .output()
        .unwrap();
    assert!(tag_out.status.success());
    let tag_json: Value = serde_json::from_slice(&tag_out.stdout).unwrap();
    assert_eq!(tag_json["checkout"]["branch"], "v1");
    assert_eq!(tag_json["freshness"]["state"], "read");
    assert_eq!(tag_json["pr"]["number"], 11);

    // 3. A2: checkout stopped mid-rebase resolves the rebasing branch and reads its cached PR.
    git(repo, &["checkout", "main"]);
    commit_file(repo, "conflict.txt", "base\n", "base conflict");
    git(repo, &["checkout", "-b", "rebase-feat"]);
    commit_file(repo, "conflict.txt", "feat\n", "feat conflict");
    git(repo, &["checkout", "main"]);
    commit_file(repo, "conflict.txt", "main\n", "main conflict");
    git(repo, &["checkout", "rebase-feat"]);
    let rebase = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rebase", "main"])
        .output()
        .unwrap();
    assert!(!rebase.status.success(), "rebase must stop on conflict");
    let rebase_head = git_stdout(repo, &["rev-parse", "HEAD"]);
    std::fs::write(
        &pr_state_path,
        serde_json::json!({
            "states": {
                repo_key.clone(): {
                    "branch": "rebase-feat",
                    "state": "open",
                    "number": 77,
                    "url": "https://github.com/org/repo/pull/77",
                    "ci": "passing",
                    "ci_sha": rebase_head,
                }
            },
            "branch_ci": {},
            "path_repos": { repo_key.clone(): "gh:github.com:org/repo" },
            "repos": {
                "gh:github.com:org/repo": {
                    "refreshed_at_ms": 1_700_000_000_000_u64,
                    "ok": true,
                    "consecutive_failures": 0,
                    "last_ok_at_ms": 1_700_000_000_000_u64,
                }
            },
            "target_seen": { repo_key: {"branch": "rebase-feat"} },
        })
        .to_string(),
    )
    .unwrap();
    let rebase_out = env
        .rimz()
        .args(["worktree", "status", "--json"])
        .output()
        .unwrap();
    assert!(rebase_out.status.success());
    let rebase_json: Value = serde_json::from_slice(&rebase_out.stdout).unwrap();
    assert_eq!(rebase_json["checkout"]["branch"], "rebase-feat");
    assert_eq!(rebase_json["freshness"]["state"], "read");
    assert_eq!(rebase_json["pr"]["number"], 77);
}

#[test]
fn worktree_status_json_stdout_snapshots() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    git(
        repo,
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    );
    env.record(repo);
    env.rimz()
        .args(["worktree", "new", "feat"])
        .assert()
        .success();
    let feat = env
        .home_root
        .join("project-worktrees/feat")
        .canonicalize()
        .unwrap();
    let feat_head = git_stdout(&feat, &["rev-parse", "HEAD"]);
    let feat_key = feat.to_string_lossy().to_string();

    let pr_state_path = env.runtime_paths().lane_path("pr-state.json");
    std::fs::create_dir_all(pr_state_path.parent().unwrap()).unwrap();
    std::fs::write(
        &pr_state_path,
        serde_json::json!({
            "states": {
                feat_key.clone(): {
                    "branch": "feat",
                    "state": "open",
                    "number": 42,
                    "url": "https://github.com/org/repo/pull/42",
                    "ci": "passing",
                    "ci_sha": feat_head,
                    "open": {
                        "head": feat_head,
                        "base": "main",
                        "behind_by": 1,
                        "mergeability": {"state": "mergeable", "head": feat_head},
                        "auto_merge": true,
                        "review": "approved",
                        "queue": {"state": "queued", "at": "2026-10-03T12:28:46Z"},
                    },
                    "stack": {
                        "below": [{"number": 41, "url": "https://github.com/org/repo/pull/41"}],
                        "above": [[{"number": 43, "url": "https://github.com/org/repo/pull/43"}]],
                    },
                }
            },
            "branch_ci": {},
            "path_repos": { feat_key.clone(): "gh:github.com:org/repo" },
            "repos": {
                "gh:github.com:org/repo": {
                    "refreshed_at_ms": 1_700_000_060_000_u64,
                    "ok": false,
                    "consecutive_failures": 1,
                    "last_ok_at_ms": 1_700_000_000_000_u64,
                    "failure_reason": "auth",
                }
            },
            "target_seen": { feat_key.clone(): {"branch": "feat"} },
        })
        .to_string(),
    )
    .unwrap();

    let normalize = |stdout: &[u8]| -> String {
        String::from_utf8(stdout.to_vec())
            .unwrap()
            .replace(&feat_key, "<checkout>")
            .replace(&feat_head, "<head>")
            .replace("2023-11-14T22:13:20Z", "<read-time>")
            .replace("2023-11-14T22:14:20Z", "<fail-time>")
            .replace("2026-10-03T12:28:46Z", "<queue-time>")
    };

    let read_out = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        read_out.status.success(),
        "{}",
        String::from_utf8_lossy(&read_out.stderr)
    );
    insta::assert_snapshot!(normalize(&read_out.stdout), @r#"
    {
      "checkout": {
        "path": "<checkout>",
        "branch": "feat",
        "head": "<head>",
        "default_branch": "main",
        "base": "main",
        "ahead": 0,
        "behind": 0,
        "owned": true,
        "dirty": false
      },
      "forge": {
        "kind": "github",
        "host": "github.com",
        "repo": "org/repo",
        "cli": "gh"
      },
      "pr": {
        "number": 42,
        "url": "https://github.com/org/repo/pull/42",
        "state": "open",
        "base": "main",
        "head": "<head>",
        "head_branch": null,
        "cross_repo": null,
        "review": "approved",
        "mergeable": "mergeable",
        "behind_by": 1,
        "auto_merge": true,
        "queue": {
          "state": "queued",
          "at": "<queue-time>"
        },
        "stack": {
          "below": [
            {
              "number": 41,
              "url": "https://github.com/org/repo/pull/41"
            }
          ],
          "above": [
            [
              {
                "number": 43,
                "url": "https://github.com/org/repo/pull/43"
              }
            ]
          ]
        }
      },
      "ci": {
        "state": "passing",
        "sha": "<head>",
        "current": true
      },
      "freshness": {
        "state": "read",
        "read_at": "<read-time>",
        "last_ok_at": "<read-time>",
        "last_failure": {
          "at": "<fail-time>",
          "reason": "auth"
        }
      }
    }
    "#);

    git(&feat, &["checkout", "-b", "other"]);
    let unread_out = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        unread_out.status.success(),
        "{}",
        String::from_utf8_lossy(&unread_out.stderr)
    );
    insta::assert_snapshot!(normalize(&unread_out.stdout), @r#"
    {
      "checkout": {
        "path": "<checkout>",
        "branch": "other",
        "head": "<head>",
        "default_branch": "main",
        "base": "main",
        "ahead": 0,
        "behind": 0,
        "owned": true,
        "dirty": false
      },
      "forge": {
        "kind": "github",
        "host": "github.com",
        "repo": "org/repo",
        "cli": "gh"
      },
      "pr": null,
      "ci": null,
      "freshness": {
        "state": "unread",
        "reason": "branch-changed",
        "read_at": null,
        "last_ok_at": "<read-time>",
        "last_failure": {
          "at": "<fail-time>",
          "reason": "auth"
        }
      }
    }
    "#);
}

#[test]
fn worktree_status_reports_base_facts_for_marked_unmarked_develop_and_no_trunk() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    env.record(repo);

    git(repo, &["checkout", "-b", "parent"]);
    commit_file(repo, "parent.txt", "parent-1\n", "parent commit 1");
    git(repo, &["checkout", "main"]);

    env.rimz()
        .args(["worktree", "new", "feat", "--base", "parent"])
        .assert()
        .success();
    let feat = env
        .home_root
        .join("project-worktrees/feat")
        .canonicalize()
        .unwrap();
    commit_file(&feat, "feat-1.txt", "one\n", "feat 1");
    commit_file(&feat, "feat-2.txt", "two\n", "feat 2");
    git(repo, &["checkout", "parent"]);
    commit_file(repo, "parent-2.txt", "parent-2\n", "parent commit 2");
    git(repo, &["checkout", "main"]);

    let common_dir = std::path::PathBuf::from(git_stdout(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ));
    let memo_path = common_dir.join("rimz-landed-memo.json");
    assert!(!memo_path.exists());

    let marked = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        marked.status.success(),
        "{}",
        String::from_utf8_lossy(&marked.stderr)
    );
    let marked_json: Value = serde_json::from_slice(&marked.stdout).unwrap();
    assert_eq!(marked_json["checkout"]["default_branch"], "main");
    assert_eq!(marked_json["checkout"]["base"], "parent");
    assert_eq!(marked_json["checkout"]["ahead"], 2);
    assert_eq!(marked_json["checkout"]["behind"], 1);
    assert!(!memo_path.exists());

    let human = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(human.status.success());
    let human_line = String::from_utf8_lossy(&human.stdout);
    let human_parts: Vec<&str> = human_line.trim().split(" · ").collect();
    assert_eq!(
        human_parts.len(),
        3,
        "human checkout line must keep its exact segments: {human_line}"
    );
    assert_eq!(human_parts[1], "feat");
    assert_eq!(human_parts[2], "unread (no origin)");

    git(repo, &["merge", "--squash", "parent"]);
    git(repo, &["commit", "-qm", "squash parent"]);
    let superseded = env
        .rimz()
        .args(["worktree", "status", feat.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(superseded.status.success());
    let superseded_json: Value = serde_json::from_slice(&superseded.stdout).unwrap();
    assert_eq!(superseded_json["checkout"]["default_branch"], "main");
    assert_eq!(superseded_json["checkout"]["base"], "main");
    assert_eq!(superseded_json["checkout"]["ahead"], 3);
    assert_eq!(superseded_json["checkout"]["behind"], 1);
    assert!(!memo_path.exists());

    git(repo, &["checkout", "-b", "unmarked"]);
    commit_file(repo, "unmarked.txt", "u\n", "unmarked commit");
    let unmarked = env
        .rimz()
        .args(["worktree", "status", "--json"])
        .output()
        .unwrap();
    assert!(unmarked.status.success());
    let unmarked_json: Value = serde_json::from_slice(&unmarked.stdout).unwrap();
    assert_eq!(unmarked_json["checkout"]["owned"], false);
    assert_eq!(unmarked_json["checkout"]["default_branch"], "main");
    assert_eq!(unmarked_json["checkout"]["base"], "main");
    assert_eq!(unmarked_json["checkout"]["ahead"], 1);
    assert_eq!(unmarked_json["checkout"]["behind"], 0);

    let origin_bare = env.home_root.join("origin-develop.git");
    git(
        &env.home_root,
        &[
            "init",
            "--bare",
            "-q",
            "-b",
            "develop",
            origin_bare.to_str().unwrap(),
        ],
    );
    let seed = env.home_root.join("seed-develop");
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "develop"]);
    git(&seed, &["config", "user.name", "Test"]);
    git(&seed, &["config", "user.email", "test@example.com"]);
    commit_file(&seed, "README.md", "hello\n", "init develop");
    git(
        &seed,
        &["remote", "add", "origin", origin_bare.to_str().unwrap()],
    );
    git(&seed, &["push", "-q", "-u", "origin", "develop"]);

    let clone_dir = env.home_root.join("develop-clone");
    git(
        &env.home_root,
        &[
            "clone",
            "-q",
            origin_bare.to_str().unwrap(),
            clone_dir.to_str().unwrap(),
        ],
    );
    git(&clone_dir, &["config", "user.name", "Test"]);
    git(&clone_dir, &["config", "user.email", "test@example.com"]);
    git(&clone_dir, &["branch", "main"]);
    git(&clone_dir, &["checkout", "-b", "topic"]);
    commit_file(&clone_dir, "topic.txt", "topic\n", "topic commit");

    let develop_out = env
        .rimz()
        .args(["worktree", "status", clone_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        develop_out.status.success(),
        "{}",
        String::from_utf8_lossy(&develop_out.stderr)
    );
    let develop_json: Value = serde_json::from_slice(&develop_out.stdout).unwrap();
    assert_eq!(develop_json["checkout"]["default_branch"], "develop");
    assert_eq!(develop_json["checkout"]["base"], "develop");
    assert_eq!(develop_json["checkout"]["ahead"], 1);
    assert_eq!(develop_json["checkout"]["behind"], 0);

    git(&clone_dir, &["tag", "develop"]);
    let tagged_out = env
        .rimz()
        .args(["worktree", "status", clone_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        tagged_out.status.success(),
        "{}",
        String::from_utf8_lossy(&tagged_out.stderr)
    );
    let tagged_json: Value = serde_json::from_slice(&tagged_out.stdout).unwrap();
    assert_eq!(tagged_json["checkout"]["default_branch"], "develop");
    assert_eq!(tagged_json["checkout"]["base"], "develop");
    assert_eq!(tagged_json["checkout"]["ahead"], 1);
    assert_eq!(tagged_json["checkout"]["behind"], 0);

    let no_trunk = env.home_root.join("no-trunk");
    std::fs::create_dir_all(&no_trunk).unwrap();
    git(&no_trunk, &["init", "-q", "-b", "custom"]);
    git(&no_trunk, &["config", "user.name", "Test"]);
    git(&no_trunk, &["config", "user.email", "test@example.com"]);
    commit_file(&no_trunk, "file.txt", "hi\n", "init custom");

    let no_trunk_out = env
        .rimz()
        .args(["worktree", "status", no_trunk.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        no_trunk_out.status.success(),
        "{}",
        String::from_utf8_lossy(&no_trunk_out.stderr)
    );
    let no_trunk_json: Value = serde_json::from_slice(&no_trunk_out.stdout).unwrap();
    assert_eq!(no_trunk_json["checkout"]["default_branch"], Value::Null);
    assert_eq!(no_trunk_json["checkout"]["base"], Value::Null);
    assert_eq!(no_trunk_json["checkout"]["ahead"], Value::Null);
    assert_eq!(no_trunk_json["checkout"]["behind"], Value::Null);
}

#[cfg(unix)]
#[test]
fn worktree_status_branch_reads_cache_probes_with_fresh_and_reports_unread() {
    if git_missing() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let repo = &env.project_root;
    init_repo(repo);
    git(
        repo,
        &["remote", "add", "origin", "https://github.com/org/repo.git"],
    );
    env.record(repo);

    git(repo, &["checkout", "-b", "stacked"]);
    commit_file(repo, "stacked.txt", "stacked\n", "stacked commit");
    let stacked_head = git_stdout(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-b", "probed", "main"]);
    commit_file(repo, "probed.txt", "probed\n", "probed commit");
    let probed_head = git_stdout(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "main"]);
    let main_head = git_stdout(repo, &["rev-parse", "HEAD"]);

    let pr_state_path = env.runtime_paths().lane_path("pr-state.json");
    std::fs::create_dir_all(pr_state_path.parent().unwrap()).unwrap();
    let seeded_cache = serde_json::json!({
        "states": {},
        "branch_ci": {},
        "path_repos": {},
        "repos": {
            "gh:github.com:org/repo": {
                "refreshed_at_ms": 1_700_000_000_000_u64,
                "ok": true,
                "consecutive_failures": 0,
                "last_ok_at_ms": 1_700_000_000_000_u64,
            }
        },
        "branches": {
            "gh:github.com:org/repo": {
                "stacked": {
                    "pr": {
                        "branch": "stacked",
                        "head_branch": "stacked",
                        "cross_repo": false,
                        "state": "open",
                        "number": 42,
                        "url": "https://github.com/org/repo/pull/42",
                        "ci": "passing",
                        "ci_sha": stacked_head,
                        "open": {
                            "head": stacked_head,
                            "base": "main",
                            "behind_by": 0,
                            "mergeability": {"state": "mergeable", "head": stacked_head},
                            "auto_merge": false,
                            "review": "approved",
                        },
                        "stack": {
                            "below": [{"number": 41, "url": "https://github.com/org/repo/pull/41"}],
                            "above": [[{"number": 43, "url": "https://github.com/org/repo/pull/43"}]],
                        },
                    },
                    "ci": "passing",
                    "ci_sha": stacked_head,
                },
                "failed-first": {
                    "unread": true,
                },
            }
        },
    })
    .to_string();
    std::fs::write(&pr_state_path, &seeded_cache).unwrap();

    let shim_dir = env.home_root.join("branch-gh-bin");
    std::fs::create_dir_all(&shim_dir).unwrap();
    let log_path = env.home_root.join("branch-gh-calls.log");
    let query_path = env.home_root.join("branch-gh-query.txt");
    let body_path = env.home_root.join("branch-gh-body.json");
    let exit_path = env.home_root.join("branch-gh-exit.txt");
    let gh_shim = shim_dir.join("gh");
    std::fs::write(
        &gh_shim,
        format!(
            "#!/bin/sh\nprintf 'call\\n' >> '{}'\nprintf '%s\\n' \"$*\" > '{}'\ncode=$(cat '{}')\ncat '{}'\nexit \"$code\"\n",
            log_path.display(),
            query_path.display(),
            exit_path.display(),
            body_path.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(&exit_path, "0").unwrap();
    std::fs::write(&body_path, "{}").unwrap();
    let call_count = || -> usize {
        std::fs::read_to_string(&log_path)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    };

    let cached_out = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", "--branch", "stacked", "--json"])
        .output()
        .unwrap();
    assert!(
        cached_out.status.success(),
        "{}",
        String::from_utf8_lossy(&cached_out.stderr)
    );
    let cached_json: Value = serde_json::from_slice(&cached_out.stdout).unwrap();
    assert!(cached_json.get("checkout").is_none());
    assert_eq!(cached_json["branch"], "stacked");
    assert_eq!(cached_json["pr"]["number"], 42);
    assert_eq!(cached_json["pr"]["head_branch"], "stacked");
    assert_eq!(cached_json["pr"]["cross_repo"], false);
    assert_eq!(cached_json["pr"]["stack"]["below"][0]["number"], 41);
    assert_eq!(cached_json["pr"]["stack"]["above"][0][0]["number"], 43);
    assert_eq!(cached_json["ci"]["state"], "passing");
    assert_eq!(cached_json["ci"]["sha"], stacked_head);
    assert_eq!(cached_json["ci"]["current"], true);
    assert_eq!(cached_json["freshness"]["state"], "read");
    assert_eq!(call_count(), 0);
    assert_eq!(
        std::fs::read_to_string(&pr_state_path).unwrap(),
        seeded_cache
    );

    let cached_human = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", "--branch", "stacked"])
        .output()
        .unwrap();
    assert!(cached_human.status.success());
    assert_eq!(
        String::from_utf8_lossy(&cached_human.stdout).trim(),
        "stacked · PR #42 open · CI passing"
    );

    git(repo, &["branch", "-D", "stacked"]);
    git(
        repo,
        &["update-ref", "refs/remotes/origin/stacked", &stacked_head],
    );
    let origin_current = env
        .rimz()
        .args(["worktree", "status", "--branch", "stacked", "--json"])
        .output()
        .unwrap();
    assert!(origin_current.status.success());
    let origin_current_json: Value = serde_json::from_slice(&origin_current.stdout).unwrap();
    assert_eq!(origin_current_json["ci"]["current"], true);

    git(
        repo,
        &["update-ref", "refs/remotes/origin/stacked", &main_head],
    );
    let origin_stale_human = env
        .rimz()
        .args(["worktree", "status", "--branch", "stacked"])
        .output()
        .unwrap();
    assert!(origin_stale_human.status.success());
    assert_eq!(
        String::from_utf8_lossy(&origin_stale_human.stdout).trim(),
        "stacked · PR #42 open · CI passing (stale)"
    );

    git(repo, &["update-ref", "-d", "refs/remotes/origin/stacked"]);
    let no_ref = env
        .rimz()
        .args(["worktree", "status", "--branch", "stacked", "--json"])
        .output()
        .unwrap();
    assert!(no_ref.status.success());
    let no_ref_json: Value = serde_json::from_slice(&no_ref.stdout).unwrap();
    assert_eq!(no_ref_json["ci"]["current"], false);
    let no_ref_human = env
        .rimz()
        .args(["worktree", "status", "--branch", "stacked"])
        .output()
        .unwrap();
    assert!(no_ref_human.status.success());
    assert_eq!(
        String::from_utf8_lossy(&no_ref_human.stdout).trim(),
        "stacked · PR #42 open · CI passing"
    );

    for missing_branch in ["missing", "failed-first"] {
        let out = env
            .rimz()
            .env("PATH", path_with_front(&shim_dir))
            .args(["worktree", "status", "--branch", missing_branch, "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let val: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["branch"], missing_branch);
        assert_eq!(val["pr"], Value::Null);
        assert_eq!(val["ci"], Value::Null);
        assert_eq!(val["freshness"]["state"], "unread");
        assert_eq!(val["freshness"]["reason"], "not-probed");

        let human = env
            .rimz()
            .env("PATH", path_with_front(&shim_dir))
            .args(["worktree", "status", "--branch", missing_branch])
            .output()
            .unwrap();
        assert!(human.status.success());
        assert_eq!(
            String::from_utf8_lossy(&human.stdout).trim(),
            format!("{missing_branch} · unread (not probed)")
        );
    }
    assert_eq!(call_count(), 0);

    let fresh_body = serde_json::json!({
        "data": {
            "repository": {
                "open": {
                    "nodes": [
                        {"number": 42, "headRefName": "base-pr", "baseRefName": "main", "isCrossRepository": false},
                        {"number": 88, "headRefName": "probed", "baseRefName": "base-pr", "isCrossRepository": false}
                    ]
                },
                "ref0": {
                    "target": {
                        "oid": probed_head,
                        "statusCheckRollup": {"state": "SUCCESS"}
                    }
                },
                "pr0": {
                    "nodes": [{
                        "number": 88,
                        "state": "OPEN",
                        "headRefName": "probed",
                        "isCrossRepository": false,
                        "statusCheckRollup": {"state": "SUCCESS", "commit": {"oid": probed_head}}
                    }]
                },
                "facts0": {
                    "nodes": [{
                        "number": 88,
                        "headRefOid": probed_head,
                        "mergeable": "MERGEABLE",
                        "isCrossRepository": false,
                        "isDraft": false,
                        "reviewDecision": "APPROVED",
                        "baseRef": {"name": "base-pr", "compare": {"behindBy": 1}},
                        "mergeQueueEntry": null,
                        "autoMergeRequest": null,
                        "timelineItems": {"nodes": []}
                    }]
                },
                "sha0": {"oid": main_head, "statusCheckRollup": {"state": "SUCCESS"}}
            }
        }
    });
    std::fs::write(&body_path, fresh_body.to_string()).unwrap();

    let fresh_out = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args([
            "worktree", "status", "--branch", "probed", "--fresh", "--json",
        ])
        .output()
        .unwrap();
    assert!(
        fresh_out.status.success(),
        "{}",
        String::from_utf8_lossy(&fresh_out.stderr)
    );
    assert_eq!(call_count(), 1);
    let query = std::fs::read_to_string(&query_path).unwrap();
    assert!(query.contains("refs/heads/probed"), "{query}");
    let fresh_json: Value = serde_json::from_slice(&fresh_out.stdout).unwrap();
    assert!(fresh_json.get("checkout").is_none());
    assert_eq!(fresh_json["branch"], "probed");
    assert_eq!(fresh_json["freshness"]["state"], "read");
    assert_eq!(fresh_json["pr"]["number"], 88);
    assert_eq!(fresh_json["pr"]["head_branch"], "probed");
    assert_eq!(fresh_json["pr"]["cross_repo"], false);
    assert_eq!(fresh_json["pr"]["stack"]["below"][0]["number"], 42);
    assert_eq!(fresh_json["ci"]["state"], "passing");
    assert_eq!(fresh_json["ci"]["sha"], probed_head);
    assert_eq!(fresh_json["ci"]["current"], true);

    let after_fresh = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args(["worktree", "status", "--branch", "probed", "--json"])
        .output()
        .unwrap();
    assert!(after_fresh.status.success());
    assert_eq!(call_count(), 1);
    let after_fresh_json: Value = serde_json::from_slice(&after_fresh.stdout).unwrap();
    assert_eq!(after_fresh_json["freshness"]["state"], "read");
    assert_eq!(after_fresh_json["pr"]["number"], 88);

    std::fs::write(&exit_path, "4").unwrap();
    std::fs::write(&body_path, "").unwrap();
    let failed_fresh = env
        .rimz()
        .env("PATH", path_with_front(&shim_dir))
        .args([
            "worktree", "status", "--branch", "probed", "--fresh", "--json",
        ])
        .output()
        .unwrap();
    assert!(
        failed_fresh.status.success(),
        "{}",
        String::from_utf8_lossy(&failed_fresh.stderr)
    );
    let failed_json: Value = serde_json::from_slice(&failed_fresh.stdout).unwrap();
    assert_eq!(failed_json["freshness"]["state"], "read");
    assert_eq!(failed_json["pr"]["number"], 88);
    assert_eq!(failed_json["freshness"]["last_failure"]["reason"], "auth");

    for empty in ["", "   "] {
        let rejected = env
            .rimz()
            .env("PATH", path_with_front(&shim_dir))
            .args(["worktree", "status", "--branch", empty])
            .output()
            .unwrap();
        assert_eq!(rejected.status.code(), Some(2));
    }
}

#[test]
fn worktree_list_warns_once_for_invalid_notifications_config() {
    if git_missing() {
        return;
    }
    let env = Env::new();
    init_repo(&env.project_root);
    env.record(&env.project_root);
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[notifications]\ntitle = \"{{bogus}}\"\n",
    )
    .unwrap();

    let output = env
        .rimz()
        .env_remove("TMUX")
        .env_remove("ZELLIJ")
        .env_remove("ZELLIJ_SESSION_NAME")
        .args(["worktree", "list"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        stderr
            .matches("per-machine notifications config invalid")
            .count(),
        1,
        "invalid warning-only config.toml must be reported once:\n{stderr}"
    );
}
