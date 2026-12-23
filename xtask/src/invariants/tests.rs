use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::*;

#[test]
fn sidebar_loop_clock_rejects_wall_reads_and_references_but_not_tests_or_clock_definition() {
    let root = temp_repo_root("sidebar-loop-clock");
    let app = root.join("crates/rimz/src/sidebar_pane/app");
    std::fs::create_dir_all(app.join("tests")).unwrap();
    for name in ["loop_state.rs", "health.rs", "remind.rs", "timing.rs"] {
        let path = app.join(name);
        for read in [
            "Instant::now()",
            "std::time::Instant::now",
            "Timestamp::now()",
            "jiff::Timestamp::now",
            "unix_now_ms()",
            "crate::utils::time::unix_now_ms",
            "start.elapsed()",
            "start . elapsed ()",
            "SystemTime::now()",
        ] {
            std::fs::write(&path, format!("fn decision() {{ {read}; }}")).unwrap();
            let error =
                ensure_sidebar_loop_runtime_uses_driver_clock(&root, std::slice::from_ref(&path))
                    .unwrap_err()
                    .to_string();
            assert!(
                error.contains("driver clock") && error.contains(name),
                "{error}"
            );
        }
        std::fs::write(&path, "fn decision() { clock.now(); }\n#[cfg(test)]\nmod tests {\nfn fixture() { Instant::now(); }\n}").unwrap();
        ensure_sidebar_loop_runtime_uses_driver_clock(&root, std::slice::from_ref(&path)).unwrap();
        std::fs::write(
            &path,
            "#[cfg(test)]\nmod tests;\nfn decision() { Instant::now(); }",
        )
        .unwrap();
        let error = ensure_sidebar_loop_runtime_uses_driver_clock(&root, &[path])
            .expect_err("a `mod tests;` mount is no test region");
        assert!(error.to_string().contains(&format!("{name}:3:")), "{error}");
    }
    let mut files = Vec::new();
    for name in ["loop_state.rs", "health.rs", "remind.rs", "timing.rs"] {
        let path = app.join(name);
        std::fs::write(&path, "fn decision() { Timestamp::now(); }").unwrap();
        files.push(path);
    }
    let error = ensure_sidebar_loop_runtime_uses_driver_clock(&root, &files)
        .unwrap_err()
        .to_string();
    assert_eq!(
        error.lines().count(),
        5,
        "all violations are reported together"
    );
    for name in [
        "clock.rs",
        "tests.rs",
        "loop_state_tests.rs",
        "tests/health.rs",
    ] {
        let path = app.join(name);
        std::fs::write(&path, "fn fixture() { Instant::now(); }").unwrap();
        ensure_sidebar_loop_runtime_uses_driver_clock(&root, &[path]).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn pane_writes_require_an_earlier_wake_in_the_same_function() {
    let root = temp_repo_root("wake-first");
    let path = root.join("crates/rimz/src/message/send.rs");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    for body in [
        "fn send() { PaneWriter::open(); hibernate::wake_pane(); }",
        "fn send() { PaneWriter::open(); }\nfn wake() { hibernate::wake_pane(); }",
        "fn send() { unrelated::wake_pane(); PaneWriter::open(); }",
    ] {
        std::fs::write(&path, body).unwrap();
        assert!(
            ensure_pane_writes_wake_first(&root, std::slice::from_ref(&path)).is_err(),
            "admitted {body}"
        );
    }
    for wake in ["wake_pane", "wake_pane_at", "wake_pane_in"] {
        std::fs::write(
            &path,
            format!("fn send() {{ hibernate::{wake}(); PaneWriter::open(); }}"),
        )
        .unwrap();
        ensure_pane_writes_wake_first(&root, std::slice::from_ref(&path)).unwrap();
    }
    std::fs::write(
        &path,
        "fn send() {}\n#[cfg(test)]\nmod tests {\nfn fixture() { PaneWriter::open(); }\n}\n",
    )
    .unwrap();
    ensure_pane_writes_wake_first(&root, std::slice::from_ref(&path)).unwrap();
    std::fs::write(
        &path,
        "const FIXTURE: &str = r\"\nmod tests {\n\";\n#[cfg(test)]\nmod tests {\n}\nfn send() { PaneWriter::open(); }\n",
    )
    .unwrap();
    let err = ensure_pane_writes_wake_first(&root, &[path])
        .expect_err("a fixture string ended the production scan")
        .to_string();
    assert!(err.contains("send.rs:7: fn send()"), "{err}");
    for relative in [
        "crates/rimz/src/mux/pane_writer.rs",
        "crates/rimz/src/message/tests.rs",
        "crates/rimz/src/message/tests/send.rs",
    ] {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "fn fixture() { PaneWriter::open(); }").unwrap();
        ensure_pane_writes_wake_first(&root, &[path]).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn mcp_server_reaches_rimz_through_its_runner_and_its_tools_leave_stdout_and_the_process_alone() {
    let root = temp_repo_root("mcp-in-process");
    let server = root.join("crates/rimz/src/mcp/server.rs");
    let cli = root.join("crates/rimz/src/cli/mcp.rs");
    let tool = root.join("crates/rimz/src/mcp_tools/wait.rs");
    let tools_mod = root.join("crates/rimz/src/mcp_tools/mod.rs");
    let elsewhere = root.join("crates/rimz/src/lsp/mod.rs");
    for path in [&server, &cli, &tool, &tools_mod, &elsewhere] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "// clean\n").unwrap();
    }
    let files = [
        server.clone(),
        cli.clone(),
        tool.clone(),
        tools_mod.clone(),
        elsewhere.clone(),
    ];
    std::fs::write(
        &elsewhere,
        format!(
            "// {}\n{}0);\n",
            concat!("Store", "::open"),
            concat!("process::", "exit(")
        ),
    )
    .unwrap();
    let cases = [
        (&server, concat!("Store", "::open")),
        (&server, concat!("crate::", "config::effective::load")),
        (&cli, concat!("rimz::", "workspace::WorkspaceResolver")),
        (&tool, concat!("print", "ln!(\"x\")")),
        (&tool, concat!("std::io::", "stdout()")),
        (&tool, concat!("std::process::", "exit(1)")),
        (&tool, concat!("std::process::", "abort()")),
        (&tool, concat!("stdout", "().write_all(b\"x\")")),
        (&tool, concat!("crate::child_process::rimz", "_exe()")),
        (
            &tool,
            concat!("crate::child_process", "::command(\"rimz\")"),
        ),
        (&server, concat!("std::process::Command", "::new(\"rimz\")")),
    ];
    for (path, entry) in cases {
        ensure_mcp_calls_run_in_process(&root, &files).unwrap();
        std::fs::write(path, format!("{entry};\n")).unwrap();
        assert!(
            ensure_mcp_calls_run_in_process(&root, &files).is_err(),
            "{} admitted {entry}",
            path.display()
        );
        std::fs::write(path, format!("// clean\nmod tests {{ {entry}; }}\n")).unwrap();
        ensure_mcp_calls_run_in_process(&root, &files).unwrap();
        std::fs::write(path, "// clean\n").unwrap();
    }
    std::fs::write(
        &tool,
        concat!("tracing::warn!(\"x\"); e", "println!(\"x\");\n"),
    )
    .unwrap();
    ensure_mcp_calls_run_in_process(&root, &files).unwrap();
    let exec = |name: &str| {
        format!(
            "impl Server {{ fn {name}(&self) {{ let _ = std::process::Command{}(\"x\").{}(); }} }}\n",
            "::new", "exec"
        )
    };
    std::fs::write(&server, exec("replace")).unwrap();
    ensure_mcp_calls_run_in_process(&root, &files).unwrap();
    std::fs::write(&server, exec("call")).unwrap();
    assert!(
        ensure_mcp_calls_run_in_process(&root, &files).is_err(),
        "an exec outside `replace`"
    );
    std::fs::write(&server, "// clean\n").unwrap();

    let admitted_tools_mod = format!(
        "pub fn restore_parent_env() {{ let _ = crate::child_process{}(\"x\").{}(); }}\n\
         impl Tools {{ fn run_host_one_shot(&self) {{ let _ = crate::child_process{}(crate::proc::rimz{}()).{}(Stdio::piped()); }} }}\n",
        "::command", "exec", "::command", "_exe", "stdout"
    );
    std::fs::write(&tools_mod, &admitted_tools_mod).unwrap();
    ensure_mcp_calls_run_in_process(&root, &files).unwrap();

    std::fs::write(
        &tools_mod,
        format!(
            "{admitted_tools_mod}fn extra() {{ let _ = crate::child_process{}(\"x\"); }}\n",
            "::command"
        ),
    )
    .unwrap();
    assert!(
        ensure_mcp_calls_run_in_process(&root, &files).is_err(),
        "a spawn outside `restore_parent_env` and `run_host_one_shot`"
    );

    std::fs::write(
        &tools_mod,
        format!(
            "impl Tools {{ fn run_host_one_shot(&self) {{ let _ = cmd.{}(std::io::{}()); }} }}\n",
            "stdout", "stdout"
        ),
    )
    .unwrap();
    assert!(
        ensure_mcp_calls_run_in_process(&root, &files).is_err(),
        "a stdout call on the same line as `.stdout(`"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn thin_park_rejects_store_entry_points_but_leaves_event_follower_alone() {
    let root = temp_repo_root("thin-park");
    let relatives = [
        "crates/rimz/src/cli/agents_cmd/exec/supervisor.rs",
        "crates/rimz/src/harness/parent_watch.rs",
        "crates/rimz/src/child_process.rs",
        "crates/rimz/src/store/follow.rs",
    ];
    for relative in relatives {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "// thin\n").unwrap();
    }
    for relative in relatives {
        let path = root.join(relative);
        for entry in [
            concat!("Store::", "open"),
            concat!("open_", "store("),
            concat!("runtime_", "projection("),
            concat!("snapshot_", "cached("),
            concat!("Ctx::", "for_workspace("),
            concat!("catch_up_", "rollup("),
            concat!("lifecycle_follow_", "seed("),
        ] {
            std::fs::write(&path, format!("// {entry}\n")).unwrap();
            assert!(
                ensure_thin_park_image(&root).is_err(),
                "{relative} admitted {entry}"
            );
        }
        std::fs::write(&path, "// thin\nmod tests { Store::open(); }\n").unwrap();
    }
    std::fs::write(
        root.join(relatives[3]),
        "// LaunchTail\nstruct FollowState;\nimpl EventFollower {\n    fn open() { Store::open(); }\n}\n",
    )
    .unwrap();
    ensure_thin_park_image(&root).unwrap();
    std::fs::write(
        root.join(relatives[3]),
        "// LaunchTail\nstruct FollowState;\nimpl EventFollower {\n    fn open() {}\n    fn poll() { Store::open(); }\n}\n",
    )
    .unwrap();
    assert!(
        ensure_thin_park_image(&root).is_err(),
        "only EventFollower::open may fold"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn room_creators_rejects_participants_but_allows_creators_and_tests() {
    let root = temp_repo_root("room-creators");
    let source = root.join("crates/rimz/src");
    for relative in [
        "cli/ctx.rs",
        "cli/hooks.rs",
        "cli/supervised/run.rs",
        "reload.rs",
        "harness/schedule/catalog.rs",
    ] {
        let path = source.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for call in ["open_store(workspace);", "Store::open(state, runtime);"] {
            std::fs::write(&path, call).unwrap();
            let err = ensure_room_creators(&root, std::slice::from_ref(&path)).unwrap_err();
            assert!(err.to_string().contains("room-choosing"));
        }
        std::fs::write(&path, "fn participant() {}\n#[cfg(test)]\nmod tests {\n    fn fixture() { Store::open(state, runtime); }\n}\n").unwrap();
        ensure_room_creators(&root, std::slice::from_ref(&path)).unwrap();
        std::fs::write(&path, "const FIXTURE: &str = r\"\nmod tests {\n\";\nfn participant() { Store::open(state, runtime); }\n").unwrap();
        let err = ensure_room_creators(&root, &[path]).unwrap_err();
        assert!(err.to_string().contains("room-choosing"));
    }
    for relative in [
        "cli/mod.rs",
        "cli/room/start.rs",
        "cli/workspace.rs",
        "launcher/checkout.rs",
        "room/birth.rs",
        "room/mod.rs",
        "harness/rebirth.rs",
        "store/mod.rs",
        "testkit.rs",
        "tests.rs",
        "caller/tests.rs",
    ] {
        let path = source.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "Store::open(state, runtime);\nopen_store(workspace);\n",
        )
        .unwrap();
        ensure_room_creators(&root, &[path]).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn inline_tests_cap_measures_the_real_module_and_not_fixture_strings() {
    let root = temp_repo_root("inline-tests-cap");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("lib.rs");
    let body = "    fn case() {}\n".repeat(INLINE_TESTS_MAX_LINES);
    std::fs::write(
        &path,
        format!(
            "const FIXTURE: &str = r\"\nmod tests {{\n{body}\";\n#[cfg(test)]\nmod tests {{}}\n"
        ),
    )
    .unwrap();
    ensure_inline_tests_stay_small(std::slice::from_ref(&path)).unwrap();
    std::fs::write(
        &path,
        format!(
            "const FIXTURE: &str = r\"\nmod tests {{\n\";\n#[cfg(test)]\nmod tests {{\n{body}}}\n"
        ),
    )
    .unwrap();
    let err = ensure_inline_tests_stay_small(&[path])
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("lib.rs:5: inline tests module spans 502 lines"),
        "{err}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn sidebar_fold_requires_caller_state() {
    let root = temp_repo_root("fold-state");
    for relative in [
        "crates/rimz/src/sidebar/enrich.rs",
        "crates/rimz/src/sidebar/enrich/nested.rs",
        "crates/rimz/src/sidebar/agent_projection.rs",
        "crates/rimz/src/sidebar/refresh/accounts.rs",
    ] {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for bypass in [
            concat!("Paths::", "for_workspace("),
            concat!("Paths::", "for_project_root("),
            concat!("RoomLoginSet::", "for_runtime("),
            concat!("DiagSink::", "for_workspace("),
            concat!("rimz_", "home("),
        ] {
            std::fs::write(&path, bypass).unwrap();
            let result = ensure_sidebar_fold_caller_state(&root, std::slice::from_ref(&path));
            if relative.contains("/refresh/") {
                result.unwrap();
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("take the room's StatePaths from the caller")
                );
            }
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn integration_identity_requires_fixture_home() {
    let root = temp_repo_root("fixture-home");
    let tests = root.join("crates/rimz/tests");
    for relative in [
        "integration/caller.rs",
        "integration/backend/tmux/reconcile.rs",
        "AGENTS.md",
    ] {
        let path = tests.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for bypass in [
            concat!("WorkspaceResolver::", "resolve("),
            concat!("StatePaths::", "for_project_root("),
            concat!("RuntimePaths::", "for_project_root("),
            concat!("StatePaths::", "for_workspace("),
            concat!("RuntimePaths::", "for_workspace("),
            concat!("WorkspaceResolver::", "persisted_project_root("),
            concat!(
                "WorkspaceResolver::",
                "resolve_participant_with_pin_recovery("
            ),
        ] {
            std::fs::write(&path, bypass).unwrap();
            let err =
                ensure_integration_fixture_home(&root, std::slice::from_ref(&path)).unwrap_err();
            assert!(err.to_string().contains("common::Env::resolve_workspace"));
        }
        std::fs::write(
            &path,
            "WorkspaceResolver::resolve_under(root, None, home);\nStatePaths::for_project_root_under(root, home);\nRuntimePaths::for_state_under(&state, runtime_root);\n",
        )
        .unwrap();
        ensure_integration_fixture_home(&root, &[path]).unwrap();
    }
    let outside = root.join("caller.rs");
    std::fs::write(&outside, concat!("WorkspaceResolver::", "resolve(")).unwrap();
    ensure_integration_fixture_home(&root, &[outside]).unwrap();
    let path = tests.join("fixtures/zellij-trace/main.rs");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, concat!("RuntimePaths::", "for_workspace(")).unwrap();
    ensure_integration_fixture_home(&root, std::slice::from_ref(&path)).unwrap();
    std::fs::write(&path, concat!("RuntimePaths::", "for_project_root(")).unwrap();
    assert!(ensure_integration_fixture_home(&root, &[path]).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn child_env_resets_reject_bypass_and_allow_owner_tests_and_markdown() {
    let root = temp_repo_root("child-env");
    let source = root.join("crates/rimz/src");
    std::fs::create_dir_all(&source).unwrap();
    let caller = source.join("caller.rs");
    let bypass = concat!("command.env_", "clear();\n");
    std::fs::write(&caller, bypass).unwrap();
    assert!(
        ensure_child_env_resets(&root, &[caller]).is_err(),
        "production child environment resets must use the coverage-preserving helper"
    );
    for relative in [
        "crates/rimz/src/child_process.rs",
        "crates/rimz/src/tests.rs",
        "crates/rimz/src/caller/tests.rs",
        "crates/rimz/src/AGENTS.md",
        "crates/rimz/tests/integration/caller.rs",
        "xtask/src/caller.rs",
    ] {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bypass).unwrap();
        ensure_child_env_resets(&root, &[path]).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn classed_paths_rejects_caller_bypass_and_unclassed_owner_paths_and_allows_tests() {
    let root = temp_repo_root("classed-paths");
    let source = root.join("crates/rimz/src");
    std::fs::create_dir_all(source.join("disk")).unwrap();
    let caller = source.join("caller.rs");
    let owner = source.join("disk/paths.rs");
    let tests = source.join("tests.rs");
    let bypass = "let path = state.root.join(\"file\");\n";
    for path in [&caller, &owner, &tests] {
        std::fs::write(path, bypass).unwrap();
    }
    assert!(
        ensure_classed_paths(&root, &[caller])
            .unwrap_err()
            .to_string()
            .contains("room paths")
    );
    ensure_classed_paths(&root, &[owner.clone(), tests]).unwrap();

    std::fs::write(&owner, "self.lane_path(\"file\")\n").unwrap();
    ensure_classed_paths(&root, std::slice::from_ref(&owner)).unwrap();
    std::fs::write(
        &owner,
        "#[cfg(test)]\nmod tests {\n    fn f() { self.root.join(\"file\"); }\n}\n",
    )
    .unwrap();
    ensure_classed_paths(&root, std::slice::from_ref(&owner)).unwrap();
    std::fs::write(&owner, "// header\nself.root.join(\"file\")\n").unwrap();
    let message = ensure_classed_paths(&root, &[owner])
        .unwrap_err()
        .to_string();
    assert!(message.contains("room paths must be built under their lifetime class directory"));
    assert!(message.contains("paths.rs:2:"), "{message}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn provider_homes_reject_process_env_reads_and_allow_ambient_snapshot_and_tests() {
    let root = temp_repo_root("provider-homes");
    let agents = root.join("crates/rimz/src/agents");
    std::fs::create_dir_all(&agents).unwrap();
    let caller = agents.join("caller.rs");
    let ambient = agents.join("login.rs");
    let tests = agents.join("tests.rs");
    let home_read = "let home = crate::utils::env::var_os(\"QWEN_HOME\");\n";
    let snapshot = "let env = crate::utils::env::snapshot();\n";
    for source in [
        home_read,
        "let home = std::env::var_os(\"GROK_HOME\");\n",
        "let auth = crate::utils::env::var(\"GROK_AUTH_PATH\");\n",
        "let env = std::env::vars_os().collect();\n",
        snapshot,
        "let env = crate::utils::env::frame_env();\n",
    ] {
        std::fs::write(&caller, source).unwrap();
        assert!(
            ensure_provider_homes_resolve_from_login_env(&root, std::slice::from_ref(&caller))
                .unwrap_err()
                .to_string()
                .contains("caller.rs:1"),
            "{source}"
        );
    }
    std::fs::write(&ambient, snapshot).unwrap();
    std::fs::write(&tests, format!("{home_read}{snapshot}")).unwrap();
    ensure_provider_homes_resolve_from_login_env(&root, &[ambient, tests]).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn library_env_accessor_rejects_direct_std_env_and_implicit_dependencies() {
    let root = temp_repo_root("env-accessor-reject");
    let lib = root.join("crates/rimz/src/sample.rs");
    std::fs::create_dir_all(lib.parent().unwrap()).unwrap();
    for bad in [
        "fn f() { let _ = std::env::var(\"FOO\"); }\n",
        "fn f() { let _ = ::std::env::var_os(\"FOO\"); }\n",
        "fn f() { let _ = std::env::vars(); }\n",
        "fn f() { let _ = std::env::vars_os(); }\n",
        "fn f() { let _ = std::env::current_dir(); }\n",
        "fn f() { let _ = std::env::temp_dir(); }\n",
        "fn f() { let _ = std::env::current_exe(); }\n",
        "fn f() { let _ = std::env::args(); }\n",
        "fn f() { let _ = std::env::args_os(); }\n",
        "fn f() { let _ = std::env::set_current_dir(\"/\"); }\n",
        "use std::env;\nfn f() {}\n",
        "use std::env as e;\nfn f() {}\n",
        "use std::{env, io};\nfn f() {}\n",
        "use std::env::var;\nfn f() {}\n",
        "fn f() { let _ = format!(\"{:?}\", std::env::var(\"FOO\")); }\n",
        "fn f() { let _ = which::which(\"git\"); }\n",
        "fn f() { let _ = which::which_all(\"git\"); }\n",
        "fn f() { let _ = which::which_in(\"git\", Some(\"/bin\"), \".\"); }\n",
        "fn f() { let _ = which::WhichConfig::new(); }\n",
        "use which::which;\nfn f() {}\n",
        "fn f(p: &std::path::Path) { let _ = std::path::absolute(p); }\n",
        "use std::path::absolute;\nfn f() {}\n",
        "fn f() { let _ = tempfile::tempdir(); }\n",
        "fn f() { let _ = tempfile::TempDir::new(); }\n",
        "fn f() { let _ = tempfile::NamedTempFile::new(); }\n",
        "fn f() { let _ = dirs::home_dir(); }\n",
        "fn f() { let _ = home::home_dir(); }\n",
        "fn f() { let _ = crate::utils::env::process::var(\"FOO\"); }\n",
        "use crate::utils::env::process as p;\nfn f() {}\n",
        "fn f() { let _ = format!(\"{:?}\", crate::utils::env::process::args()); }\n",
    ] {
        std::fs::write(&lib, bad).unwrap();
        let err = ensure_library_uses_env_accessor(&root, std::slice::from_ref(&lib))
            .expect_err(&format!("expected rejection for:\n{bad}"));
        assert!(
            err.to_string().contains("sample.rs:"),
            "unexpected error for {bad}: {err}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn library_env_accessor_allows_exempt_paths_tests_and_admitted_process_callers() {
    let root = temp_repo_root("env-accessor-allow");
    let src = root.join("crates/rimz/src");
    let direct = "fn f() { let _ = std::env::var(\"FOO\"); let _ = tempfile::tempdir(); }\n";
    let exempt_paths = [
        src.join("utils/env.rs"),
        src.join("cli/hooks.rs"),
        src.join("main.rs"),
        src.join("bin/extra.rs"),
        src.join("foo/tests.rs"),
        src.join("foo/bar_tests.rs"),
        src.join("foo/tests/case.rs"),
    ];
    for path in &exempt_paths {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, direct).unwrap();
    }

    let mod_parent = src.join("foo/mod.rs");
    let cfg_test_mod = src.join("foo/helper.rs");
    std::fs::write(&mod_parent, "#[cfg(test)]\nmod helper;\n").unwrap();
    std::fs::write(&cfg_test_mod, direct).unwrap();

    let inline_ok = src.join("clean.rs");
    std::fs::write(
        &inline_ok,
        r#"
struct S {
    #[cfg(test)]
    _dir: Option<tempfile::TempDir>,
}

fn ok(err: which::Error) -> String {
    let _ = err;
    let _ = crate::utils::env::var("FOO");
    #[cfg(test)]
    {
        let _ = std::env::var("UNIT_ONLY");
    }
    // std::env::var("COMMENT")
    "std::env::var which::which tempfile::tempdir".to_owned()
}

#[cfg(test)]
fn helper() {
    let _ = std::env::current_dir();
    let _ = tempfile::tempdir();
}

#[cfg(all(test, unix))]
mod unix_tests {
    fn u() {
        let _ = tempfile::tempdir();
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    fn t() {
        let _ = env::var("FOO");
        let _ = which::which("git");
    }
}
"#,
    )
    .unwrap();

    let admitted = src.join("build_id.rs");
    std::fs::write(
        &admitted,
        "fn exe() { let _ = crate::utils::env::process::current_exe(); }\n",
    )
    .unwrap();

    let mut files = exempt_paths.to_vec();
    files.extend([mod_parent, cfg_test_mod, inline_ok, admitted.clone()]);
    ensure_library_uses_env_accessor(&root, &files).unwrap();

    std::fs::write(&admitted, "fn exe() { let _ = std::env::current_exe(); }\n").unwrap();
    assert!(
        ensure_library_uses_env_accessor(&root, std::slice::from_ref(&admitted))
            .unwrap_err()
            .to_string()
            .contains("build_id.rs:")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn library_command_constructor_rejects_direct_spawns_and_async_process() {
    let root = temp_repo_root("command-constructor-reject");
    let lib = root.join("crates/rimz/src/sample.rs");
    std::fs::create_dir_all(lib.parent().unwrap()).unwrap();
    for bad in [
        "use std::process::Command;\nfn f() { let _ = Command::new(\"sh\"); }\n",
        "fn f() { let _ = std::process::Command::new(\"sh\"); }\n",
        "use std::process;\nfn f() { let _ = process::Command::new(\"sh\"); }\n",
        "fn f() { let _ = <std::process::Command>::new(\"sh\"); }\n",
        "use std::process::Command as RawCmd;\nfn f() { let _ = RawCmd::new(\"sh\"); }\n",
        "fn f() { let _ = format!(\"{:?}\", std::process::Command::new(\"sh\")); }\n",
        "fn f() { let _ = tokio::process::Command::new(\"sh\"); }\n",
        "use tokio::process;\nfn f() {}\n",
        "fn f() { let _ = async_process::Command::new(\"sh\"); }\n",
        "use async_process::Command;\nfn f() {}\n",
    ] {
        std::fs::write(&lib, bad).unwrap();
        let err = ensure_library_uses_command_constructor(&root, std::slice::from_ref(&lib))
            .expect_err(&format!("expected rejection for:\n{bad}"));
        assert!(
            err.to_string().contains("sample.rs:"),
            "unexpected error for {bad}: {err}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn library_command_constructor_allows_type_imports_exempt_paths_and_tests() {
    let root = temp_repo_root("command-constructor-allow");
    let src = root.join("crates/rimz/src");
    let direct = "fn f() { let _ = std::process::Command::new(\"sh\"); }\n";
    let exempt_paths = [
        src.join("child_process.rs"),
        src.join("cli/hooks.rs"),
        src.join("main.rs"),
        src.join("bin/extra.rs"),
        src.join("foo/tests.rs"),
        src.join("foo/bar_tests.rs"),
        src.join("foo/tests/case.rs"),
    ];
    for path in &exempt_paths {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, direct).unwrap();
    }

    let mod_parent = src.join("foo/mod.rs");
    let cfg_test_mod = src.join("foo/helper.rs");
    std::fs::write(&mod_parent, "#[cfg(test)]\nmod helper;\n").unwrap();
    std::fs::write(&cfg_test_mod, direct).unwrap();

    let inline_ok = src.join("clean.rs");
    std::fs::write(
        &inline_ok,
        r#"
use std::process::Command;

fn ok(cmd: &mut Command) -> Command {
    let _ = cmd;
    #[cfg(test)]
    {
        let _ = Command::new("sh");
    }
    // Command::new("comment")
    let _ = "std::process::Command::new";
    crate::child_process::command("sh")
}

#[cfg(test)]
fn helper() {
    let _ = std::process::Command::new("sh");
}

#[cfg(all(test, unix))]
mod unix_tests {
    fn u() {
        let _ = std::process::Command::new("sh");
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    fn t() {
        let _ = Command::new("sh");
    }
}
"#,
    )
    .unwrap();

    let mut files = exempt_paths.to_vec();
    files.extend([mod_parent, cfg_test_mod, inline_ok]);
    ensure_library_uses_command_constructor(&root, &files).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives under the workspace root")
        .to_path_buf()
}

#[test]
fn presence_wasm_magic_predicate_accepts_wasm_header() {
    assert!(crate::build::is_wasm_module(b"\0asm\x01\0\0\0"));
    assert!(!crate::build::is_wasm_module(b"not-wasm"));
}

#[test]
fn vendored_presence_plugin_is_fresh_for_this_tree() {
    ensure_presence_plugin_vendored(&repo_root()).unwrap();
}

#[test]
fn presence_plugin_provenance_flags_source_mismatch() {
    let provenance = crate::build::PluginProvenance {
        source_sha256: "recorded-source".to_owned(),
        wasm_sha256: "wasm".to_owned(),
        rustc: "rustc".to_owned(),
    };

    let err = ensure_presence_plugin_provenance_matches(
        &provenance,
        "current-source",
        "wasm",
        Path::new("plugin.provenance.json"),
        Path::new("plugin.wasm"),
    )
    .unwrap_err();

    assert!(err.to_string().contains("stale"));
    assert!(err.to_string().contains("plugin-refresh"));
}

#[test]
fn presence_plugin_provenance_flags_wasm_mismatch() {
    let provenance = crate::build::PluginProvenance {
        source_sha256: "source".to_owned(),
        wasm_sha256: "recorded-wasm".to_owned(),
        rustc: "rustc".to_owned(),
    };

    let err = ensure_presence_plugin_provenance_matches(
        &provenance,
        "source",
        "current-wasm",
        Path::new("plugin.provenance.json"),
        Path::new("plugin.wasm"),
    )
    .unwrap_err();

    assert!(err.to_string().contains("plugin.wasm"));
    assert!(err.to_string().contains("checksum"));
    assert!(err.to_string().contains("plugin-refresh"));
}

#[test]
fn package_include_list_covers_build_inputs() {
    let manifest = r#"
[package]
include = [
    "/presence/rimz-presence-zellij.wasm",
    "/presence/rimz-presence-zellij.wasm.provenance.json",
    "/pricing/litellm-pricing.json",
    "/logos",
    "/keymaps",
]
"#;

    ensure_include_covers_build_inputs(manifest).unwrap();
}

#[test]
fn package_include_list_flags_missing_provider_logos() {
    let manifest = r#"
[package]
include = [
    "/presence/rimz-presence-zellij.wasm",
    "/presence/rimz-presence-zellij.wasm.provenance.json",
    "/pricing/litellm-pricing.json",
]
"#;

    let err = ensure_include_covers_build_inputs(manifest).unwrap_err();
    assert!(err.to_string().contains("/logos"), "{err}");
}

#[test]
fn package_include_list_flags_missing_keymaps() {
    let manifest = r#"
[package]
include = [
    "/presence/rimz-presence-zellij.wasm",
    "/presence/rimz-presence-zellij.wasm.provenance.json",
    "/pricing/litellm-pricing.json",
    "/logos",
]
"#;

    let err = ensure_include_covers_build_inputs(manifest).unwrap_err();
    assert!(err.to_string().contains("/keymaps"), "{err}");
}

#[test]
fn package_include_list_flags_missing_presence_wasm() {
    let manifest = r#"
[package]
include = [
    "/presence/rimz-presence-zellij.wasm.provenance.json",
    "/pricing/litellm-pricing.json",
]
"#;

    let err = ensure_include_covers_build_inputs(manifest).unwrap_err();
    assert!(
        err.to_string()
            .contains("/presence/rimz-presence-zellij.wasm")
    );
}

#[test]
fn package_include_list_flags_missing_presence_provenance() {
    let manifest = r#"
[package]
include = [
    "/presence/rimz-presence-zellij.wasm",
    "/pricing/litellm-pricing.json",
]
"#;

    let err = ensure_include_covers_build_inputs(manifest).unwrap_err();
    assert!(
        err.to_string()
            .contains("/presence/rimz-presence-zellij.wasm.provenance.json")
    );
}

#[test]
fn package_include_list_flags_missing_pricing_snapshot() {
    let manifest = r#"
[package]
include = [
    "/presence/rimz-presence-zellij.wasm",
    "/presence/rimz-presence-zellij.wasm.provenance.json",
]
"#;

    let err = ensure_include_covers_build_inputs(manifest).unwrap_err();
    assert!(err.to_string().contains("/pricing/litellm-pricing.json"));
}

#[test]
fn read_only_boundaries_reject_store_run_wake_sender() {
    let root = temp_repo_root("read-only-run-wake");
    for relative in [
        "agents/adapters/codex/spend.rs",
        "sidebar/mod.rs",
        "wakeup/mod.rs",
        "harness/orphan_sweep.rs",
    ] {
        let path = root.join("crates/rimz/src").join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // The sidebar's import makes the harness file part of its graph.
        let edge = "use crate::harness::orphan_sweep::enforce;\n";
        std::fs::write(&path, format!("use crate::store::run::wake_run;\n{edge}")).unwrap();
        let files = [path];
        let result = if relative.starts_with("agents/") {
            ensure_spend_parser_boundaries(&root, &files)
        } else {
            ensure_sidebar_graph_read_only(&root, &files, &[])
        };
        assert!(result.unwrap_err().to_string().contains("read-only"));
        std::fs::write(
            &files[0],
            format!("use crate::store::run::RunRecord;\n{edge}"),
        )
        .unwrap();
        ensure_spend_parser_boundaries(&root, &files).unwrap();
        ensure_sidebar_graph_read_only(&root, &files, &[]).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}

fn write_sidebar_graph(root: &Path, files: &[(&str, &str)]) {
    for (relative, text) in files {
        let path = root.join("crates/rimz/src").join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

#[test]
fn sidebar_graph_searches_harness_files_reached_through_imports_only() {
    let root = temp_repo_root("sidebar-graph-walk");
    let writer = "use crate::store::writer::LaunchLogin;";
    write_sidebar_graph(
        &root,
        &[
            (
                "sidebar/mod.rs",
                "use crate::harness::schedule::run_log::Row;",
            ),
            ("harness/schedule.rs", "pub mod run_log; pub mod runner;"),
            (
                "harness/schedule/run_log.rs",
                "use super::run_control::Lock;",
            ),
            ("harness/schedule/run_control.rs", writer),
            ("harness/schedule/runner.rs", writer),
        ],
    );
    // No harness file is in the tracked list: the walk reads the tree.
    let error = ensure_sidebar_graph_read_only(&root, &[], &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("read-only"), "{error}");
    assert!(
        error.contains(&format!(
            "crates/rimz/src/harness/schedule/run_control.rs:1: {writer}"
        )),
        "{error}"
    );
    assert!(!error.contains("runner.rs"), "{error}");

    let tested = format!("fn lock() {{}}\n#[cfg(test)]\nmod tests {{\n    {writer}\n}}\n");
    write_sidebar_graph(&root, &[("harness/schedule/run_control.rs", &tested)]);
    ensure_sidebar_graph_read_only(&root, &[], &[]).unwrap();
    let declared = format!("#[cfg(test)]\nmod tests;\n{writer}\n");
    write_sidebar_graph(&root, &[("harness/schedule/run_control.rs", &declared)]);
    let error = ensure_sidebar_graph_read_only(&root, &[], &[])
        .unwrap_err()
        .to_string();
    assert!(error.contains("run_control.rs:3:"), "{error}");
    write_sidebar_graph(&root, &[("harness/schedule/run_control.rs", &tested)]);
    let walked = sidebar_graph_harness_files(&root).unwrap();
    assert_eq!(
        walked,
        BTreeSet::from(
            ["schedule/run_log.rs", "schedule/run_control.rs"]
                .map(|name| Path::new("crates/rimz/src/harness").join(name))
        )
    );

    write_sidebar_graph(&root, &[("harness/schedule/run_log.rs", "fn {")]);
    let error = ensure_sidebar_graph_read_only(&root, &[], &[])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("crates/rimz/src/harness/schedule/run_log.rs"),
        "{error}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn sidebar_graph_exemptions_walk_through_and_fail_when_stale() {
    let root = temp_repo_root("sidebar-graph-exempt");
    let writer = "use crate::store::writer::LaunchLogin;";
    write_sidebar_graph(
        &root,
        &[
            ("sidebar/mod.rs", "use crate::harness::run::load;"),
            (
                "harness/run.rs",
                &format!("{writer}\nuse super::assist_log::Row;"),
            ),
            ("harness/assist_log.rs", ""),
            ("harness/window.rs", writer),
        ],
    );
    let exempt = [("crates/rimz/src/harness/run.rs", "imports the launch login")];
    ensure_sidebar_graph_read_only(&root, &[], &exempt).unwrap();

    write_sidebar_graph(&root, &[("harness/assist_log.rs", writer)]);
    let error = ensure_sidebar_graph_read_only(&root, &[], &exempt)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("crates/rimz/src/harness/assist_log.rs:1:"),
        "{error}"
    );
    write_sidebar_graph(&root, &[("harness/assist_log.rs", "")]);

    let unreached = [(
        "crates/rimz/src/harness/window.rs",
        "imports the launch login",
    )];
    let error = ensure_sidebar_graph_read_only(&root, &[], &[exempt[0], unreached[0]])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "crates/rimz/src/harness/window.rs: exempt, but the sidebar graph no longer reaches it"
        ),
        "{error}"
    );

    let clean = [(
        "crates/rimz/src/harness/assist_log.rs",
        "imports the launch login",
    )];
    let error = ensure_sidebar_graph_read_only(&root, &[], &[exempt[0], clean[0]])
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(
            "crates/rimz/src/harness/assist_log.rs: exempt, but carries no banned import"
        ),
        "{error}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn sidebar_graph_on_the_real_tree_reaches_split_and_child_files_only() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let walked = sidebar_graph_harness_files(root).unwrap();
    let schedule = Path::new("crates/rimz/src/harness/schedule");
    for name in ["run_control.rs", "task_record.rs"] {
        assert!(walked.contains(&schedule.join(name)), "{name}: {walked:?}");
    }
    for name in ["runner.rs", "window.rs"] {
        assert!(!walked.contains(&schedule.join(name)), "{name}: {walked:?}");
    }
}

#[test]
fn spend_parser_path_predicate_covers_nested_modules() {
    let agents_root = Path::new("/repo/crates/rimz/src/agents");

    assert!(is_agent_spend_parser_path(
        &agents_root.join("adapters/codex/spend.rs"),
        agents_root,
    ));
    assert!(is_agent_spend_parser_path(
        &agents_root.join("adapters/codex/spend/wire.rs"),
        agents_root,
    ));
    assert!(is_agent_spend_parser_path(
        &agents_root.join("transcript_fs.rs"),
        agents_root,
    ));
    assert!(is_agent_spend_parser_path(
        &agents_root.join("adapters/plugin/probes.rs"),
        agents_root,
    ));
    assert!(!is_agent_spend_parser_path(
        &agents_root.join("adapters/codex/mod.rs"),
        agents_root,
    ));
    assert!(!is_agent_spend_parser_path(
        Path::new("/repo/crates/rimz/src/sidebar/spend/wire.rs"),
        agents_root,
    ));
}

#[test]
fn generic_process_consumers_require_normalized_adapter_decisions() {
    let root = temp_repo_root("normalized-agent-process-decisions");
    let hooks = root.join("crates/rimz/src/cli/hooks.rs");
    let apply = root.join("crates/rimz/src/hook_drain/apply.rs");
    let owner = root.join("crates/rimz/src/hook_drain/owner.rs");
    let pane_probe = root.join("crates/rimz/src/proc/pane_probe.rs");
    for path in [&hooks, &apply, &owner, &pane_probe] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    std::fs::write(
        &hooks,
        "fn f() { rimz::agents::codex::pid_is_codex_daemon(1); }\n",
    )
    .expect("write forbidden hook decision");
    std::fs::write(
        &apply,
        "fn f(definition: &AgentDefinition) { definition.hook_ingress(None); }\n",
    )
    .expect("write normalized apply decision");
    std::fs::write(
        &owner,
        "fn f(definition: &AgentDefinition) { definition.hook_ingress(None); }\n",
    )
    .expect("write normalized hook decision");
    std::fs::write(
        &pane_probe,
        "fn f(command: &str) { crate::agents::registry::command_agent_kind(command); }\n",
    )
    .expect("write normalized process decision");

    let err = ensure_normalized_agent_process_decisions(
        &root,
        &[
            hooks.clone(),
            apply.clone(),
            owner.clone(),
            pane_probe.clone(),
        ],
    )
    .unwrap_err();
    assert!(err.to_string().contains("normalized adapter or registry"));
    assert!(err.to_string().contains(&hooks.display().to_string()));
    assert!(!err.to_string().contains(&apply.display().to_string()));
    assert!(!err.to_string().contains(&owner.display().to_string()));
    assert!(!err.to_string().contains(&pane_probe.display().to_string()));

    std::fs::write(
        &hooks,
        "fn f(definition: &AgentDefinition) { definition.hook_ingress(None); }\n",
    )
    .expect("write normalized hook decision");
    ensure_normalized_agent_process_decisions(&root, &[hooks, apply, owner, pane_probe]).unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn provider_implementations_stay_behind_the_agents_boundary() {
    let root = temp_repo_root("private-agent-adapters");
    let consumer = root.join("crates/rimz/src/cli/bad.rs");
    let provider = root.join("crates/rimz/src/agents/adapters/codex/mod.rs");
    for path in [&consumer, &provider] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    std::fs::write(
        &consumer,
        "fn f() { crate::agents::adapters::codex::probe(); }\n",
    )
    .expect("write forbidden provider import");
    std::fs::write(&provider, "pub struct CodexAdapter;\n").expect("write private adapter");

    let err = ensure_private_agent_adapter_boundary(&root, &[consumer.clone(), provider.clone()])
        .expect_err("consumer provider import is rejected");
    assert!(err.to_string().contains(&consumer.display().to_string()));
    assert!(!err.to_string().contains(&provider.display().to_string()));

    std::fs::write(
        &consumer,
        "fn f() { crate::agents::definition_by_kind(\"codex\"); }\n",
    )
    .expect("write neutral lookup");
    ensure_private_agent_adapter_boundary(&root, &[consumer, provider]).unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn adapter_derived_kinds_use_the_typed_descriptor_accessor() {
    let root = temp_repo_root("typed-adapter-kind");
    let supervised = root.join("crates/rimz/src/cli/supervised.rs");
    let run = root.join("crates/rimz/src/cli/supervised/run.rs");
    let lifecycle = root.join("crates/rimz/src/hook_drain/lifecycle/mod.rs");
    for path in [&supervised, &run, &lifecycle] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    std::fs::write(&run, "fn clean() {}\n").expect("write clean run");
    std::fs::write(&lifecycle, "fn clean() {}\n").expect("write clean lifecycle");
    std::fs::write(
        &supervised,
        "fn f(definition: &AgentDefinition) { AgentKind::new_unchecked(\n definition.spec().kind\n); }\n",
    )
    .expect("write unchecked adapter kind");

    let files = [supervised.clone(), run, lifecycle];
    let err = ensure_adapter_kinds_stay_typed(&root, &files)
        .expect_err("adapter-derived unchecked kind is rejected");
    assert!(err.to_string().contains("typed kind_id"));

    std::fs::write(
        &supervised,
        "fn f(definition: &AgentDefinition) { let _ = definition.spec().kind_id(); }\n",
    )
    .expect("write typed adapter kind");
    ensure_adapter_kinds_stay_typed(&root, &files).unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pinned_invariant_paths_fail_when_missing() {
    let root = temp_repo_root("pinned-invariant-paths");

    let process_pins = [
        "crates/rimz/src/cli/hooks.rs",
        "crates/rimz/src/hook_drain/apply.rs",
        "crates/rimz/src/hook_drain/owner.rs",
        "crates/rimz/src/proc/pane_probe.rs",
    ];
    let participant_pins = [
        "crates/rimz/src/cli/hooks.rs",
        "crates/rimz/src/cli/pane.rs",
        "crates/rimz/src/cli/sidebar.rs",
        "crates/rimz/src/cli/statusline.rs",
        "crates/rimz/src/cli/supervised/pane.rs",
        "crates/rimz/src/hook_drain.rs",
        "crates/rimz/src/hook_drain/apply.rs",
    ];
    let adapter_kind_pins = [
        "crates/rimz/src/cli/supervised.rs",
        "crates/rimz/src/cli/supervised/run.rs",
        "crates/rimz/src/hook_drain/lifecycle/mod.rs",
    ];

    let write_files = |relatives: &[&str]| -> Vec<PathBuf> {
        relatives
            .iter()
            .map(|relative| {
                let path = root.join(relative);
                std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
                std::fs::write(&path, "fn clean() {}\n").expect("write clean file");
                path
            })
            .collect()
    };

    // Each check rejects a missing pinned file or directory prefix and names it.
    let process_files = write_files(&process_pins[..3]);
    let err = ensure_normalized_agent_process_decisions(&root, &process_files)
        .expect_err("missing pane_probe pin must fail");
    assert!(
        err.to_string()
            .contains("crates/rimz/src/proc/pane_probe.rs"),
        "{err}"
    );

    let participant_files = write_files(&participant_pins[..6]);
    let err = ensure_participant_identity(&root, &participant_files)
        .expect_err("missing participant pin must fail");
    let message = err.to_string();
    assert!(
        message.ends_with(": crates/rimz/src/hook_drain"),
        "{message}"
    );
    assert!(
        !message.contains("crates/rimz/src/hook_drain.rs"),
        "{message}"
    );

    let adapter_files = write_files(&adapter_kind_pins[..2]);
    let err = ensure_adapter_kinds_stay_typed(&root, &adapter_files)
        .expect_err("missing hook_drain/lifecycle prefix pin must fail");
    assert!(
        err.to_string()
            .contains("crates/rimz/src/hook_drain/lifecycle"),
        "{err}"
    );

    // Once every pinned path exists and is tracked, all three pass.
    let all_process = write_files(&process_pins);
    ensure_normalized_agent_process_decisions(&root, &all_process).unwrap();

    let all_participants = write_files(&participant_pins);
    ensure_participant_identity(&root, &all_participants).unwrap();

    let all_adapter_kinds = write_files(&adapter_kind_pins);
    ensure_adapter_kinds_stay_typed(&root, &all_adapter_kinds).unwrap();

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn participant_identity_covers_nested_cli_files_by_basename() {
    let root = temp_repo_root("participant-identity-nested-cli");
    let base_files = [
        "crates/rimz/src/cli/hooks.rs",
        "crates/rimz/src/cli/pane.rs",
        "crates/rimz/src/cli/sidebar.rs",
        "crates/rimz/src/cli/statusline.rs",
        "crates/rimz/src/cli/supervised/pane.rs",
        "crates/rimz/src/hook_drain.rs",
        "crates/rimz/src/hook_drain/apply.rs",
    ];
    let mut files: Vec<PathBuf> = base_files
        .iter()
        .map(|relative| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, "fn clean() {}\n").expect("write clean file");
            path
        })
        .collect();
    let nested_cli = root.join("crates/rimz/src/cli/room/pane.rs");
    let nested_test = root.join("crates/rimz/src/cli/room/tests/pane.rs");
    for path in [&nested_cli, &nested_test] {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            path,
            concat!("fn f() { WorkspaceResolver::", "resolve(); }\n"),
        )
        .expect("write forbidden resolver");
        files.push(path.clone());
    }

    let err = ensure_participant_identity(&root, &files)
        .expect_err("nested cli/room/pane.rs calling WorkspaceResolver::resolve must fail");
    let message = err.to_string();
    assert!(
        message.contains(&nested_cli.display().to_string()),
        "{message}"
    );
    assert!(
        !message.contains(&nested_test.display().to_string()),
        "{message}"
    );

    std::fs::write(
        &nested_cli,
        "fn f() { WorkspaceResolver::resolve_participant(); }\n",
    )
    .expect("write allowed resolver");
    ensure_participant_identity(&root, &files).unwrap();

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pinned_invariant_paths_reject_tests_only_or_non_rust_directories() {
    let root = temp_repo_root("pinned-invariant-tests-only-dir");
    let write_files = |relatives: &[&str]| -> Vec<PathBuf> {
        relatives
            .iter()
            .map(|relative| {
                let path = root.join(relative);
                std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
                std::fs::write(&path, "fn clean() {}\n").expect("write clean file");
                path
            })
            .collect()
    };

    let participant_tests_only = write_files(&[
        "crates/rimz/src/cli/hooks.rs",
        "crates/rimz/src/cli/pane.rs",
        "crates/rimz/src/cli/sidebar.rs",
        "crates/rimz/src/cli/statusline.rs",
        "crates/rimz/src/cli/supervised/pane.rs",
        "crates/rimz/src/hook_drain.rs",
        "crates/rimz/src/hook_drain/tests.rs",
    ]);
    let err = ensure_participant_identity(&root, &participant_tests_only)
        .expect_err("tests-only hook_drain directory must fail pin existence");
    assert!(
        err.to_string().ends_with(": crates/rimz/src/hook_drain"),
        "{err}"
    );

    let participant_md_only = write_files(&[
        "crates/rimz/src/cli/hooks.rs",
        "crates/rimz/src/cli/pane.rs",
        "crates/rimz/src/cli/sidebar.rs",
        "crates/rimz/src/cli/statusline.rs",
        "crates/rimz/src/cli/supervised/pane.rs",
        "crates/rimz/src/hook_drain.rs",
        "crates/rimz/src/hook_drain/README.md",
    ]);
    let err = ensure_participant_identity(&root, &participant_md_only)
        .expect_err("markdown-only hook_drain directory must fail pin existence");
    assert!(
        err.to_string().ends_with(": crates/rimz/src/hook_drain"),
        "{err}"
    );

    let adapter_tests_only = write_files(&[
        "crates/rimz/src/cli/supervised.rs",
        "crates/rimz/src/cli/supervised/run.rs",
        "crates/rimz/src/hook_drain/lifecycle/tests.rs",
    ]);
    let err = ensure_adapter_kinds_stay_typed(&root, &adapter_tests_only)
        .expect_err("tests-only lifecycle directory must fail pin existence");
    assert!(
        err.to_string()
            .ends_with(": crates/rimz/src/hook_drain/lifecycle"),
        "{err}"
    );

    let adapter_md_only = write_files(&[
        "crates/rimz/src/cli/supervised.rs",
        "crates/rimz/src/cli/supervised/run.rs",
        "crates/rimz/src/hook_drain/lifecycle/README.md",
    ]);
    let err = ensure_adapter_kinds_stay_typed(&root, &adapter_md_only)
        .expect_err("markdown-only lifecycle directory must fail pin existence");
    assert!(
        err.to_string()
            .ends_with(": crates/rimz/src/hook_drain/lifecycle"),
        "{err}"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn sidebar_event_log_reads_must_route_through_rollup() {
    let root = temp_repo_root("sidebar-event-log-boundary");
    let bad = root.join("crates/rimz/src/sidebar/enrich/bad.rs");
    let renderer_bad = root.join("crates/rimz/src/sidebar_pane/app/bad.rs");
    let test_file = root.join("crates/rimz/src/sidebar/enrich/tests.rs");
    for path in [&bad, &renderer_bad, &test_file] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    let direct_read = concat!(
        "fn f() { crate::store::event_log",
        "::",
        "read_all(path); }\n"
    );
    let offset_read = concat!("fn f() { event_log", "::", "read_from_offset(path, 0); }\n");
    std::fs::write(&bad, direct_read).expect("write bad source");
    std::fs::write(&renderer_bad, offset_read).expect("write bad renderer source");
    std::fs::write(&test_file, direct_read).expect("write test source");

    let err = ensure_sidebar_event_log_reads_through_rollup(
        &root,
        &[bad.clone(), renderer_bad.clone(), test_file.clone()],
    )
    .unwrap_err();
    assert!(err.to_string().contains("fold through RollupCursor"));
    assert!(err.to_string().contains(&bad.display().to_string()));
    assert!(!err.to_string().contains(&test_file.display().to_string()));

    let err =
        ensure_sidebar_event_log_reads_through_rollup(&root, std::slice::from_ref(&renderer_bad))
            .unwrap_err();
    assert!(err.to_string().contains("fold through RollupCursor"));
    assert!(
        err.to_string()
            .contains(&renderer_bad.display().to_string())
    );

    ensure_sidebar_event_log_reads_through_rollup(&root, &[test_file]).unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn sidebar_enrich_stays_projection_only() {
    let root = temp_repo_root("sidebar-enrich-projection-only");
    let bad = root.join("crates/rimz/src/sidebar/enrich/bad.rs");
    let refresh = root.join("crates/rimz/src/sidebar/refresh/usage.rs");
    for path in [&bad, &refresh] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    std::fs::write(&bad, "fn f() { std::process::Command::new(\"git\"); }\n")
        .expect("write bad source");
    std::fs::write(
        &refresh,
        "fn f() { std::process::Command::new(\"rimz\"); }\n",
    )
    .expect("write refresh source");

    let err =
        ensure_sidebar_enrich_projection_only(&root, &[bad.clone(), refresh.clone()]).unwrap_err();
    assert!(err.to_string().contains("projection-only"));
    assert!(err.to_string().contains(&bad.display().to_string()));
    assert!(!err.to_string().contains(&refresh.display().to_string()));

    ensure_sidebar_enrich_projection_only(&root, &[refresh]).unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn long_lived_renderers_cannot_construct_spending_walkers() {
    let root = temp_repo_root("spending-walker-ownership");
    let data_plane = root.join("crates/rimz/src/sidebar/refresh/mod.rs");
    let data_plane_test = root.join("crates/rimz/src/sidebar/enrich/tests.rs");
    let sidebar = root.join("crates/rimz/src/sidebar_pane/app/cache_refresh.rs");
    let held = root.join("crates/rimz/src/cli/stats/hold.rs");
    let direct = root.join("crates/rimz/src/cli/stats/mod.rs");
    for path in [&data_plane, &data_plane_test, &sidebar, &held, &direct] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
        std::fs::write(path, "fn f() { SpendingWalker::new(); }\n").expect("write source");
    }

    let err = ensure_spending_walker_ownership(
        &root,
        &[
            data_plane.clone(),
            data_plane_test.clone(),
            sidebar.clone(),
            held.clone(),
            direct.clone(),
        ],
    )
    .unwrap_err();
    assert!(err.to_string().contains("elected spending service"));
    assert!(err.to_string().contains(&data_plane.display().to_string()));
    assert!(
        !err.to_string()
            .contains(&data_plane_test.display().to_string())
    );
    assert!(err.to_string().contains(&sidebar.display().to_string()));
    assert!(err.to_string().contains(&held.display().to_string()));
    assert!(!err.to_string().contains(&direct.display().to_string()));

    ensure_spending_walker_ownership(&root, &[direct]).unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn agent_domain_cannot_depend_on_sidebar_code() {
    let root = temp_repo_root("agents-sidebar-boundary");
    let production = root.join("crates/rimz/src/agents/spending/engine.rs");
    let comment_only = root.join("crates/rimz/src/agents/account.rs");
    let tests = root.join("crates/rimz/src/agents/spending/tests.rs");
    for path in [&production, &comment_only, &tests] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    std::fs::write(&production, "fn f() { crate::sidebar::refresh(); }\n").expect("source");
    std::fs::write(
        &comment_only,
        "//! `crate::sidebar` consumes published state.\n/* crate::sidebar */\n",
    )
    .expect("comments");
    std::fs::write(&tests, "fn f() { crate::sidebar::fixture(); }\n").expect("tests");

    let err = ensure_agents_do_not_depend_on_sidebar(
        &root,
        &[production.clone(), comment_only.clone(), tests.clone()],
    )
    .unwrap_err();
    assert!(err.to_string().contains("must not depend on sidebar"));
    assert!(err.to_string().contains(&production.display().to_string()));
    assert!(
        !err.to_string()
            .contains(&comment_only.display().to_string())
    );
    assert!(!err.to_string().contains(&tests.display().to_string()));

    ensure_agents_do_not_depend_on_sidebar(&root, &[comment_only, tests]).unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn snapshot_projection_diagnostics_stay_debug_level() {
    let root = temp_repo_root("snapshot-projection-diagnostics");
    let bad = root.join("crates/rimz/src/store/snapshot/view/bad.rs");
    let test_file = root.join("crates/rimz/src/store/snapshot/view/tests/logging.rs");
    for path in [&bad, &test_file] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    std::fs::write(
        &bad,
        "fn f() { tracing::warn!(\"repeated projection\"); }\n",
    )
    .expect("write bad source");
    std::fs::write(
        &test_file,
        "fn f() { tracing::warn!(\"test diagnostic\"); }\n",
    )
    .expect("write test source");

    let err = ensure_snapshot_projection_stays_quiet(&root, &[bad.clone(), test_file.clone()])
        .unwrap_err();
    assert!(err.to_string().contains("diagnostics stay debug!-level"));
    assert!(err.to_string().contains(&bad.display().to_string()));
    assert!(!err.to_string().contains(&test_file.display().to_string()));

    ensure_snapshot_projection_stays_quiet(&root, &[test_file]).unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pane_auto_use_invariant_allows_marked_run_failure_capture_only() {
    let root = temp_repo_root("pane-capture-boundary");
    let allowed = root.join("crates/rimz/src/cli/supervised/pane.rs");
    let codex_allowed = root.join("crates/rimz/src/sidebar/refresh/sessions.rs");
    let bad = root.join("crates/rimz/src/cli/supervised/bad.rs");
    for path in [&allowed, &codex_allowed, &bad] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    std::fs::write(
        &allowed,
        concat!(
            "fn f(backend: &dyn MuxBackend, pane: &PaneId) {\n",
            "    // rimz-invariant: run-failure-capture\n",
            "    backend.capture_pane(pane, None, false);\n",
            "}\n",
        ),
    )
    .expect("write allowed source");
    std::fs::write(
        &codex_allowed,
        concat!(
            "fn f(backend: &dyn MuxBackend, pane: &PaneId) {\n",
            "    // rimz-invariant: turn-death-confirmation\n",
            "    backend.capture_pane(pane, Some(60), false);\n",
            "}\n",
        ),
    )
    .expect("write codex allowed source");
    std::fs::write(
        &bad,
        "fn f(backend: &dyn MuxBackend, pane: &PaneId) { backend.capture_pane(pane, None, false); }\n",
    )
    .expect("write bad source");

    ensure_no_core_pane_auto_use(&root, std::slice::from_ref(&allowed)).unwrap();
    ensure_no_core_pane_auto_use(&root, &[allowed.clone(), codex_allowed.clone()]).unwrap();
    let err =
        ensure_no_core_pane_auto_use(&root, &[bad.clone(), allowed, codex_allowed]).unwrap_err();
    assert!(err.to_string().contains("capture"));
    assert!(err.to_string().contains(&bad.display().to_string()));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pane_auto_use_invariant_ignores_declarations() {
    let root = temp_repo_root("pane-declarations");
    let fake = root.join("crates/rimz/src/cli/supervised/tests.rs");
    std::fs::create_dir_all(fake.parent().expect("test path has parent")).expect("mkdir");
    let declarations = concat!(
        "impl MuxBackend for Fake {\n",
        "    fn capture_pane(&self) -> Result<PaneCapture> { panic!() }\n",
        "    pub fn send_keys(&self) -> Result<()> { panic!() }\n",
        "    fn  send_key(&self) -> Result<()> { panic!() }\n",
        "}\n",
    );
    std::fs::write(&fake, declarations).expect("write declarations");
    ensure_no_core_pane_auto_use(&root, std::slice::from_ref(&fake)).unwrap();

    std::fs::write(
        &fake,
        format!("{declarations}fn f(fake: &Fake) {{ fake.capture_pane(); }}\n"),
    )
    .expect("write call");
    let err = ensure_no_core_pane_auto_use(&root, std::slice::from_ref(&fake)).unwrap_err();
    assert!(err.to_string().contains(&format!("{}:6:", fake.display())));
    assert!(!err.to_string().contains(&format!("{}:2:", fake.display())));
    let _ = std::fs::remove_dir_all(root);
}

fn temp_repo_root(label: &str) -> PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system time after epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("{label}-{}-{unique}", std::process::id()))
}

#[test]
fn tests_path_component_matches_nested_test_trees() {
    assert!(path_has_tests_component(Path::new("tests/mod.rs")));
    assert!(path_has_tests_component(Path::new(
        "labels/tests/glyphs.rs"
    )));
    assert!(!path_has_tests_component(Path::new(
        "labels/contest/glyphs.rs"
    )));
}

#[test]
fn hardcoded_palette_colors_are_rejected() {
    let root = temp_repo_root("palette-colors");
    let palette = root.join("crates/rimz/src/cli/palette");
    std::fs::create_dir_all(&palette).unwrap();
    let path = palette.join("ui.rs");
    std::fs::write(&path, "fn draw() { Color::Red; }").unwrap();
    assert!(
        ensure_no_hardcoded_ui_colors(&root, &[path]).is_err(),
        "palette renderers must reject hardcoded colors"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn ui_color_exemptions_cover_the_carrier_edge_and_tests() {
    // The render-side theme module mints ratatui carriers.
    assert!(ui_color_exempt(Path::new("theme.rs")));
    assert!(ui_color_exempt(Path::new("theme/component.rs")));
    // Tests assert carrier→slot mappings, inline or in a tests tree.
    assert!(ui_color_exempt(Path::new("labels/tests/meters.rs")));
    assert!(ui_color_exempt(Path::new("tests/process.rs")));
    // Ordinary render code must name intent. Scheme parsing, OKLab math, and
    // the shared ANSI serializer live outside the scanned render roots, so
    // those names carry no exemption here.
    assert!(!ui_color_exempt(Path::new("ansi.rs")));
    assert!(!ui_color_exempt(Path::new("scheme.rs")));
    assert!(!ui_color_exempt(Path::new("oklab.rs")));
    assert!(!ui_color_exempt(Path::new("compose.rs")));
    assert!(!ui_color_exempt(Path::new("labels/meters.rs")));
    assert!(!ui_color_exempt(Path::new("sections/agent_card/gauge.rs")));
}

#[test]
fn ui_glyph_exemptions_cover_animation_and_tests() {
    // Animation owns the spinner frame sequences.
    assert!(ui_glyph_exempt(Path::new("animation.rs")));
    // Tests assert rendered shapes, inline or in a tests tree.
    assert!(ui_glyph_exempt(Path::new("labels/tests/meters.rs")));
    assert!(ui_glyph_exempt(Path::new("tests/process.rs")));
    // Ordinary render code routes through theme.glyph(GlyphRole::…), including
    // the render-side theme module — the shipped catalog lives in the shared
    // theme core, outside this scan.
    assert!(!ui_glyph_exempt(Path::new("theme.rs")));
    assert!(!ui_glyph_exempt(Path::new("theme/component.rs")));
    assert!(!ui_glyph_exempt(Path::new("labels/meters.rs")));
    assert!(!ui_glyph_exempt(Path::new("sections/provider.rs")));
}

#[test]
fn ui_glyph_violations_flag_literals_but_skip_comments_and_tests() {
    assert_eq!(ui_glyph_violation_lines("let glyph = \"◇\";\n").len(), 1);
    assert_eq!(ui_glyph_violation_lines("let glyph = \"❄\";\n").len(), 1);
    assert_eq!(ui_glyph_violation_lines("let glyph = \"⋯ bg\";\n").len(), 1);
    assert_eq!(ui_glyph_violation_lines("let chip = \"[ ▸ \";\n").len(), 1);
    assert_eq!(ui_glyph_violation_lines("let chip = \"[ ▾ \";\n").len(), 1);
    assert!(ui_glyph_violation_lines("// `◇` in docs\n").is_empty());
    assert!(
        ui_glyph_violation_lines("mod tests {\nlet glyph = \"◇\";\n}\n").is_empty(),
        "inline tests may assert rendered shapes"
    );
    assert_eq!(
        ui_glyph_violation_lines("#[cfg(test)]\nmod tests;\nlet glyph = \"◇\";\n"),
        [(3, "let glyph = \"◇\";")],
        "a `mod tests;` mount is no test region"
    );
}

#[test]
fn inline_tests_region_reads_a_commented_mount_as_a_mount() {
    fn lines(text: &str) -> Vec<(usize, &str)> {
        lines_outside_inline_tests(text).collect()
    }
    assert_eq!(
        lines("mod tests; // sibling file\nfn prod() {}\n"),
        [(1, "mod tests; // sibling file"), (2, "fn prod() {}")],
        "a trailing comment does not hide the mount's `;`"
    );
    assert_eq!(
        lines("fn prod() {}\nmod tests { // inline\nfn t() {}\n}\n"),
        [(1, "fn prod() {}")],
        "an inline body with a trailing comment still opens the region"
    );
}

#[test]
fn sidebar_render_clock_scans_past_a_tests_mount_but_skips_inline_tests() {
    let root = temp_repo_root("sidebar-render-clock");
    let path = root.join("crates/rimz/src/sidebar_pane/render/row.rs");
    std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    let now = concat!("Timestamp", "::", "now()");
    std::fs::write(&path, format!("mod tests {{\nfn f() {{ {now}; }}\n}}\n")).expect("write");
    ensure_sidebar_render_runtime_uses_snapshot_clock(&root, std::slice::from_ref(&path))
        .expect("inline tests may read the wall clock");
    std::fs::write(
        &path,
        format!("#[cfg(test)]\nmod tests;\nfn f() {{ {now}; }}\n"),
    )
    .expect("write");
    let error = ensure_sidebar_render_runtime_uses_snapshot_clock(&root, &[path])
        .expect_err("a `mod tests;` mount is no test region");
    assert!(error.to_string().contains("row.rs:3:"), "{error}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn ui_color_violations_flag_color_variants_but_allow_the_reset_sentinel() {
    // A named ANSI hue is intent — flagged.
    let named = format!(
        "    theme.style({}, Modifier::empty());",
        concat!("Color", "::", "Yellow")
    );
    assert_eq!(ui_color_violation_lines(&named).len(), 1);

    // A hand-picked Indexed/Rgb literal bypasses the pipeline — flagged too, so
    // a `const HOT: Color = Color::Indexed(201)` cannot slip past the gate.
    let indexed = concat!("    const HOT: Color = Color", "::", "Indexed(201);");
    assert_eq!(ui_color_violation_lines(indexed).len(), 1);
    let rgb = concat!("    let c = Color", "::", "Rgb(1, 2, 3);");
    assert_eq!(ui_color_violation_lines(rgb).len(), 1);

    // `Color::Reset` is the one allowed path; a config `ThemeColor` is a
    // different type the boundary guard must not catch.
    let allowed = concat!(
        "fx.filter(Color",
        "::",
        "Reset);\n",
        "let g = ThemeColor",
        "::",
        "Indexed(34);\n",
    );
    assert!(ui_color_violation_lines(allowed).is_empty());

    // An inline test module legitimately asserts carrier→slot mappings.
    let in_tests = concat!(
        "fn prod() {}\n",
        "mod tests {\n",
        "    let c = Color",
        "::",
        "Red;\n",
        "}\n",
    );
    assert!(ui_color_violation_lines(in_tests).is_empty());

    // A `mod tests;` line mounts a sibling file; the production code after it is
    // still scanned.
    let mounted = concat!(
        "#[cfg(test)]\n",
        "mod tests;\n",
        "let c = Color",
        "::",
        "Red;\n"
    );
    assert_eq!(
        ui_color_violation_lines(mounted),
        [(3, concat!("let c = Color", "::", "Red;"))]
    );
}

#[test]
fn cli_color_provenance_flags_carriers_but_exempts_palette_and_inline_tests() {
    let root = temp_repo_root("cli-color-provenance");
    let bad = root.join("crates/rimz/src/cli/list.rs");
    let palette = root.join("crates/rimz/src/cli/render/palette.rs");
    for path in [&bad, &palette] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    let carrier = concat!("let c = anstyle", "::", "Color::Ansi256(v);\n");
    std::fs::write(&bad, carrier).expect("write bad source");
    std::fs::write(&palette, carrier).expect("write palette source");

    let err = ensure_cli_color_provenance(&root, &[bad.clone(), palette.clone()]).unwrap_err();
    assert!(err.to_string().contains("render::palette accessors"));
    assert!(err.to_string().contains(&bad.display().to_string()));
    assert!(!err.to_string().contains(&palette.display().to_string()));
    assert!(
        cli_color_violation_lines(&format!("mod tests {{\n{carrier}}}\n")).is_empty(),
        "inline tests may assert carrier shapes"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn brand_resolution_invariant_keeps_descriptor_reads_in_theme_core() {
    let root = temp_repo_root("brand-resolution-home");
    let bad = root.join("crates/rimz/src/cli/agents_cmd/list.rs");
    let provider = root.join("crates/rimz/src/theme/provider.rs");
    for path in [&bad, &provider] {
        std::fs::create_dir_all(path.parent().expect("test path has parent")).expect("mkdir");
    }
    let read = concat!("let c = descriptor.brand", ".color_rgb;\n");
    std::fs::write(&bad, read).expect("write bad source");
    std::fs::write(&provider, read).expect("write provider source");

    let err =
        ensure_brand_resolution_single_home(&root, &[bad.clone(), provider.clone()]).unwrap_err();
    assert!(err.to_string().contains("resolve_provider_identity"));
    assert!(err.to_string().contains(&bad.display().to_string()));
    assert!(!err.to_string().contains(&provider.display().to_string()));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn zellij_actions_must_name_the_session() {
    let root = temp_repo_root("zellij-action-session");
    let zellij = root.join("crates/rimz/src/mux/zellij");
    std::fs::create_dir_all(&zellij).unwrap();
    let backend = zellij.join("backend.rs");
    let bare = concat!("self.cmd().args([\"act", "ion\", \"detach\"])\n");
    let named = concat!(
        "self.cmd().args([\"--sess",
        "ion\", session, \"act",
        "ion\"])\n"
    );

    std::fs::write(&backend, bare).unwrap();
    let err =
        ensure_zellij_actions_name_the_session(&root, std::slice::from_ref(&backend)).unwrap_err();
    assert!(err.to_string().contains("ZellijBackend::zellij_action"));

    std::fs::write(&backend, named).unwrap();
    ensure_zellij_actions_name_the_session(&root, std::slice::from_ref(&backend)).unwrap();

    let keymap = "json!({\"action\": [\"MoveFocus\", \"Left\"]})\n";
    std::fs::write(&backend, keymap).unwrap();
    assert!(
        ensure_zellij_actions_name_the_session(&root, std::slice::from_ref(&backend)).is_ok(),
        "a keymap JSON field is not a Zellij CLI action"
    );
    std::fs::write(&backend, format!("{keymap}{bare}")).unwrap();
    assert!(ensure_zellij_actions_name_the_session(&root, std::slice::from_ref(&backend)).is_err());

    let tests = zellij.join("tests.rs");
    std::fs::write(&tests, bare).unwrap();
    ensure_zellij_actions_name_the_session(&root, std::slice::from_ref(&tests)).unwrap();
}

#[test]
fn deep_journeys_without_a_backend_prefix_are_flagged() {
    let text = "#[test]\nfn tmux_room() {}\n\n#[test]\n#[ignore]\nfn account_room() {\n}\n\nfn helper() {}\n\n#[test]\nfn zellij_room() {}\n";
    assert_eq!(unprefixed_deep_journeys(text), vec![(6, "account_room")]);
}

#[test]
fn template_sections_match_header_lines_not_mentions() {
    let text = "# Settings live in [theme.display.popup] below.\n[theme.display]\n# [agents]\n## [colors.primary]\n";
    assert!(template_has_section_header(text, "[theme.display]"));
    assert!(template_has_section_header(text, "[agents]"));
    assert!(template_has_section_header(text, "[colors.primary]"));
    assert!(
        !template_has_section_header(text, "[theme.display.popup]"),
        "a comment that mentions a section is not its header"
    );
}

#[test]
fn image_permit_grant_is_minted_only_by_the_host_mint() {
    let root = temp_repo_root("image-permit-mint");
    let grants = [
        concat!("ImagePermit::", "grant_by", "_host()"),
        concat!("ImagePermit", "(())"),
    ];
    let cases = [
        ("crates/rimz/src/sidebar_pane/app/image_permit.rs", true),
        ("crates/rimz/src/sidebar_pane/pixel/permit.rs", true),
        (
            "crates/rimz/src/sidebar_pane/app/loop_state/tests/hidden.rs",
            true,
        ),
        ("crates/rimz/src/sidebar_pane/app/tests.rs", true),
        ("crates/rimz/src/testkit/host_pass.rs", true),
        ("docs/internals/sidebar/pets.md", true),
        ("crates/rimz/src/sidebar_pane/pixel/mod.rs", false),
        ("crates/rimz/src/sidebar_pane/pixel/meter.rs", false),
        ("crates/rimz/src/sidebar_pane/app/loop_state.rs", false),
        ("crates/rimz/src/sidebar_pane/app/paint.rs", false),
        ("crates/rimz/src/sidebar_pane/AGENTS.md", false),
    ];
    for (relative, allowed) in cases {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for grant in grants {
            std::fs::write(&path, format!("fn mint() {{ {grant}; }}\n")).unwrap();
            let result =
                ensure_image_permit_minted_only_by_host(&root, std::slice::from_ref(&path));
            match result {
                Ok(()) => assert!(allowed, "{relative} must reject {grant}"),
                Err(error) => {
                    assert!(!allowed, "{relative} must admit {grant}: {error}");
                    assert!(error.to_string().contains("image permit"), "{error}");
                }
            }
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn support_report_is_confined_to_reporting() {
    let root = temp_repo_root("support-report-confined");
    let needles = [
        concat!("crate::agents::support_", "levels()"),
        concat!("crate::agents::support_", "grids()"),
        concat!("crate::agents::support_", "levels::AdapterSupport"),
        concat!("include_str!(\"support_", "report/report.json\")"),
        concat!("crate::agents::support_", "report::build()"),
    ];
    let disallowed = [
        "crates/rimz/src/harness/budget.rs",
        "crates/rimz/src/cli/setup.rs",
        "crates/rimz/src/agents/definition.rs",
    ];
    for relative in disallowed {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for snippet in needles {
            std::fs::write(&path, format!("fn runtime() {{ {snippet}; }}\n")).unwrap();
            let err =
                ensure_support_report_confined_to_reporting(&root, std::slice::from_ref(&path))
                    .expect_err(&format!("{relative} must reject {snippet}"));
            assert!(err.to_string().contains("reporting code"), "{err}");
        }
        // A comment opener inside a string, raw string, or char literal hides nothing after it.
        for prefix in [
            "const GLOB: &str = \"**/*.jsonl\";\n",
            "const URL: &str = \"https://example.invalid\"; ",
            "const RAW: &str = r#\"a \"/* b\"#;\n",
            "const QUOTE: char = '\"'; const OPEN: &str = \"/*\";\n",
        ] {
            let snippet = needles[0];
            std::fs::write(&path, format!("{prefix}fn runtime() {{ {snippet}; }}\n")).unwrap();
            let err =
                ensure_support_report_confined_to_reporting(&root, std::slice::from_ref(&path))
                    .expect_err(&format!("{relative} must reject {snippet} after {prefix}"));
            assert!(err.to_string().contains("reporting code"), "{err}");
        }
        for type_name in [
            "AdapterSupport",
            "AreaProgress",
            "GridCell",
            "GridCellState",
            "GridRow",
            "MissingElement",
            "MissingOutcome",
            "ProgressByArea",
            "SupportGrids",
            "SupportLevel",
        ] {
            std::fs::write(
                &path,
                format!("fn runtime(grade: &crate::agents::{type_name}) {{}}\n"),
            )
            .unwrap();
            let err =
                ensure_support_report_confined_to_reporting(&root, std::slice::from_ref(&path))
                    .expect_err(&format!("{relative} must reject {type_name}"));
            assert!(err.to_string().contains("reporting code"), "{err}");
        }
        // Comments and inline `mod tests` are exempt.
        std::fs::write(
            &path,
            concat!(
                "//! Replayed into `support_",
                "report/report.json` for `support_",
                "levels`.\n",
                "/* outer /* nested support_",
                "levels */ still support_",
                "report */\n",
                "const QUOTE: char = '\"'; // support_",
                "levels after a quote char\n",
                "fn life<'a>(text: &'a str) -> &'a str { text } // it's support_",
                "levels\n",
                "fn runtime() {}\n",
                "#[cfg(test)]\n",
                "mod tests {\n",
                "    fn fixture() { let _ = crate::agents::support_",
                "levels(); }\n",
                "}\n",
            ),
        )
        .unwrap();
        ensure_support_report_confined_to_reporting(&root, std::slice::from_ref(&path)).unwrap();
    }

    // Admitted reporting files and test files pass.
    for relative in [
        "crates/rimz/src/agents/support_levels.rs",
        "crates/rimz/src/agents/support_report/mod.rs",
        "crates/rimz/src/cli/coverage.rs",
        "crates/rimz/src/cli/coverage/tests.rs",
        "crates/rimz/src/agents/tests/support_check.rs",
        "crates/rimz/src/cli/accounts/report_tests.rs",
    ] {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            concat!(
                "const RAW: &str = include_str!(\"support_",
                "report/report.json\");\n",
                "fn report() { let _ = crate::agents::support_",
                "levels(); }\n",
            ),
        )
        .unwrap();
        ensure_support_report_confined_to_reporting(&root, std::slice::from_ref(&path)).unwrap();
    }

    // `agents/mod.rs` admits only its module declarations and `pub use` re-export,
    // never runtime references.
    let agents_mod = root.join("crates/rimz/src/agents/mod.rs");
    std::fs::create_dir_all(agents_mod.parent().unwrap()).unwrap();
    let allowed_agents_mod = concat!(
        "mod support_",
        "levels;\n",
        "#[cfg(test)]\n",
        "mod support_",
        "report;\n",
        "pub use support_",
        "levels::{\n",
        "    AdapterSupport, GridCell, GridCellState, GridRow, SupportGrids, SupportLevel,\n",
        "    support_",
        "grids, support_",
        "levels,\n",
        "};\n",
        "pub fn preflight_hooks() {}\n",
    );
    std::fs::write(&agents_mod, allowed_agents_mod).unwrap();
    ensure_support_report_confined_to_reporting(&root, std::slice::from_ref(&agents_mod)).unwrap();

    for bad_tail in [
        concat!(
            "pub fn preflight_hooks() { let _ = support_",
            "levels(); }\n"
        ),
        concat!(
            "pub fn preflight_hooks() { let _ = include_str!(\"support_",
            "report/report.json\"); }\n"
        ),
        concat!(
            "pub use support_",
            "levels::support_",
            "levels; fn sneaky() { let _ = support_",
            "levels(); }\n"
        ),
    ] {
        std::fs::write(&agents_mod, format!("{allowed_agents_mod}{bad_tail}")).unwrap();
        let err =
            ensure_support_report_confined_to_reporting(&root, std::slice::from_ref(&agents_mod))
                .expect_err(&format!("agents/mod.rs must reject {bad_tail}"));
        assert!(err.to_string().contains("reporting code"), "{err}");
    }

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn comment_check_admits_each_allowed_kind_and_ignores_strings_and_out_of_scope() {
    let root = temp_repo_root("comments-allowed");
    let cli = root.join("crates/rimz/src/cli/sample.rs");
    let show = root.join("crates/rimz/src/cli/agents_cmd/show.rs");
    let pane = root.join("crates/rimz/src/cli/supervised/pane.rs");
    let sessions = root.join("crates/rimz/src/sidebar/refresh/sessions.rs");
    let prod = root.join("crates/rimz/src/sample.rs");
    let test_file = root.join("crates/rimz/src/sample_tests.rs");
    let out_of_scope = root.join("crates/rimz/build.rs");
    let bench_file = root.join("crates/rimz/benches/hot.rs");
    for path in [
        &cli,
        &show,
        &pane,
        &sessions,
        &prod,
        &test_file,
        &out_of_scope,
        &bench_file,
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }

    std::fs::write(
        &cli,
        concat!(
            "/// Top-level CLI doc.\n",
            "#[derive(clap::Parser)]\n",
            "struct RootCli {\n",
            "    /// Field help.\n",
            "    #[arg(long)]\n",
            "    name: String,\n",
            "}\n",
            "/// Args container doc.\n",
            "#[derive(Debug, Args)]\n",
            "struct SubArgs {\n",
            "    /// Flag help.\n",
            "    #[arg(short)]\n",
            "    flag: bool,\n",
            "}\n",
            "/// Subcommand enum doc.\n",
            "#[derive(Subcommand)]\n",
            "enum Cmd {\n",
            "    /// Variant about.\n",
            "    Run {\n",
            "        /// Struct-variant field help.\n",
            "        #[arg(long)]\n",
            "        target: String,\n",
            "    },\n",
            "    /// Nested subcommand about.\n",
            "    #[command(subcommand)]\n",
            "    Nested(SubArgs),\n",
            "}\n",
            "#[derive(ValueEnum)]\n",
            "enum Mode {\n",
            "    /// Variant value help.\n",
            "    Fast,\n",
            "}\n",
            "/// Combined ValueEnum + JsonSchema container doc.\n",
            "#[derive(ValueEnum, schemars::JsonSchema)]\n",
            "enum SchemaMode {\n",
            "    /// Variant doc.\n",
            "    Normal,\n",
            "}\n",
            "/// JsonSchema container doc.\n",
            "#[derive(JsonSchema)]\n",
            "enum Block {\n",
            "    /// Variant doc.\n",
            "    Step {\n",
            "        /// Variant field doc.\n",
            "        #[arg(skip)]\n",
            "        id: String,\n",
            "    },\n",
            "}\n",
        ),
    )
    .unwrap();

    std::fs::write(
        &prod,
        concat!(
            "const URL: &str = \"https://example.com//path\";\n",
            "const BLOCK: &str = \"/* not a comment */\";\n",
            "const RAW: &str = r#\"/// not a doc\n/* also not */\"#;\n",
            "const BRAW: &[u8] = br#\"// not a comment\"#;\n",
            "const QUOTE: char = '\"';\n",
            "const ESC: char = '\\'';\n",
            "#[cfg(test)]\n",
            "fn test_only() {}\n",
            "fn demo(items: &[i32], ptr: *const i32) -> i32 {\n",
            "    // items validated non-empty at entry.\n",
            "    let first = items.first().unwrap();\n",
            "    let second = items.last().expect(\"non-empty\"); // validated above\n",
            "    // chain starts here and ends in unwrap.\n",
            "    let third = items\n",
            "        .iter()\n",
            "        .next()\n",
            "        .unwrap();\n",
            "    let fourth = items\n",
            "        .iter()\n",
            "        // directly above unwrap call.\n",
            "        .unwrap();\n",
            "    let Some(fifth) = items.first() else {\n",
            "        // let-else unreachable.\n",
            "        unreachable!(\"checked non-empty\");\n",
            "    };\n",
            "    // one-line let-else unreachable.\n",
            "    let Some(sixth) = items.first() else { unreachable!() };\n",
            "    // macro holding unwrap.\n",
            "    let _ = vec![items.first().unwrap()];\n",
            "    let _ = match *first {\n",
            "        0 => 1,\n",
            "        // impossible branch.\n",
            "        _ => unreachable!(),\n",
            "    };\n",
            "    if *second < 0 {\n",
            "        // guarded invariant.\n",
            "        panic!(\"negative\");\n",
            "    }\n",
            "    // SAFETY: pointer is aligned and valid for this read.\n",
            "    // Second line of the safety justification.\n",
            "    let deref = unsafe { *ptr };\n",
            "    let deref2 = unsafe { *ptr }; // SAFETY: valid pointer.\n",
            "    #[expect(unsafe_code, reason = \"ptr valid\")]\n",
            "    // SAFETY: directly above unsafe block.\n",
            "    unsafe {\n",
            "        let _ = *ptr;\n",
            "    }\n",
            "    *first + *second + *third + *fourth + *fifth + *sixth + deref + deref2\n",
            "}\n",
            "// SAFETY: caller guarantees invariants.\n",
            "#[expect(unsafe_code, reason = \"ffi\")]\n",
            "unsafe fn raw_op() {}\n",
            "// SAFETY: foreign ABI matches declarations.\n",
            "unsafe extern \"C\" {\n",
            "    fn raw_ext();\n",
            "}\n",
            "// SAFETY: allocator contract holds.\n",
            "#[expect(unsafe_code, reason = \"trait\")]\n",
            "unsafe impl Send for Holder {}\n",
            "// SAFETY: marker trait contract.\n",
            "unsafe trait Marker {}\n",
            "// SAFETY: static export name matches symbol.\n",
            "#[cfg(unix)]\n",
            "#[expect(unsafe_code, reason = \"export\")]\n",
            "#[unsafe(export_name = \"sym\")]\n",
            "static SYM: u8 = 0;\n",
            "struct Holder;\n",
        ),
    )
    .unwrap();

    std::fs::write(
        &test_file,
        concat!(
            "fn fixture(ptr: *const i32) -> i32 {\n",
            "    // SAFETY: safety notes remain allowed in tests.\n",
            "    unsafe { *ptr }\n",
            "}\n",
        ),
    )
    .unwrap();

    std::fs::write(
        &show,
        concat!(
            "fn f(backend: &Backend) {\n",
            "    backend\n",
            "        // rimz-invariant: explicit-agent-show-capture\n",
            "        .capture_pane();\n",
            "}\n",
        ),
    )
    .unwrap();
    std::fs::write(
        &pane,
        concat!(
            "fn f(backend: &Backend) {\n",
            "    // rimz-invariant: run-failure-capture\n",
            "    backend.capture_pane();\n",
            "}\n",
        ),
    )
    .unwrap();
    std::fs::write(
        &sessions,
        concat!(
            "fn f(backend: &Backend) {\n",
            "    // rimz-invariant: turn-death-confirmation\n",
            "    if let Ok(_) = backend.capture_pane() {}\n",
            "}\n",
        ),
    )
    .unwrap();

    std::fs::write(
        &out_of_scope,
        "// out of scope build script\nfn main() {}\n",
    )
    .unwrap();
    std::fs::write(&bench_file, "// out of scope bench\nfn main() {}\n").unwrap();

    let files = [
        cli,
        show,
        pane,
        sessions,
        prod,
        test_file,
        out_of_scope,
        bench_file,
    ];
    comments::ensure_no_disallowed_comments(&root, &files).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn comment_check_rejects_every_near_miss_and_formats_actionable_failure() {
    let cases: &[(&str, &str, &str, usize)] = &[
        (
            "non_derive_doc",
            "crates/rimz/src/a.rs",
            "/// Plain struct doc.\nstruct Plain;\n",
            1,
        ),
        (
            "non_derive_block_doc",
            "crates/rimz/src/a.rs",
            "/** Plain fn doc. */\nfn plain() {}\n",
            1,
        ),
        (
            "derive_block_doc",
            "crates/rimz/src/cli/a.rs",
            "#[derive(Args)]\nstruct A {\n    /** Block field help. */\n    #[arg(long)]\n    verbose: bool,\n}\n",
            3,
        ),
        (
            "inner_line_doc",
            "crates/rimz/src/cli/a.rs",
            "//! Module header.\n#[derive(Args)]\nstruct Cli {}\n",
            1,
        ),
        (
            "inner_block_doc",
            "crates/rimz/src/a.rs",
            "/*! Inner block doc. */\nfn f() {}\n",
            1,
        ),
        (
            "plain_block_comment",
            "crates/rimz/src/a.rs",
            "fn f() { /* note */ let _ = 1; }\n",
            1,
        ),
        (
            "value_enum_container_doc",
            "crates/rimz/src/cli/a.rs",
            "/// Dropped ValueEnum container doc.\n#[derive(ValueEnum)]\nenum Mode { Fast }\n",
            1,
        ),
        (
            "flatten_field_doc",
            "crates/rimz/src/cli/a.rs",
            "#[derive(Args)]\nstruct A {\n    /// Dropped flatten doc.\n    #[command(flatten)]\n    inner: B,\n}\n",
            3,
        ),
        (
            "subcommand_field_doc",
            "crates/rimz/src/cli/a.rs",
            "#[derive(Args)]\nstruct A {\n    /// Dropped subcommand field doc.\n    #[command(subcommand)]\n    cmd: Cmd,\n}\n",
            3,
        ),
        (
            "skip_field_doc",
            "crates/rimz/src/cli/a.rs",
            "#[derive(Args)]\nstruct A {\n    /// Dropped skip doc.\n    #[arg(skip = 1)]\n    hidden: u8,\n}\n",
            3,
        ),
        (
            "from_global_field_doc",
            "crates/rimz/src/cli/a.rs",
            "#[derive(Args)]\nstruct A {\n    /// Dropped from_global doc.\n    #[arg(from_global)]\n    flag: bool,\n}\n",
            3,
        ),
        (
            "subcommand_flatten_variant_doc",
            "crates/rimz/src/cli/a.rs",
            "#[derive(Subcommand)]\nenum Cmd {\n    /// Dropped flatten variant doc.\n    #[command(flatten)]\n    Extra(Other),\n}\n",
            3,
        ),
        (
            "subcommand_skip_variant_doc",
            "crates/rimz/src/cli/a.rs",
            "#[derive(Subcommand)]\nenum Cmd {\n    /// Dropped skip variant doc.\n    #[command(skip)]\n    Hidden,\n}\n",
            3,
        ),
        (
            "value_enum_skip_variant_doc",
            "crates/rimz/src/cli/a.rs",
            "#[derive(ValueEnum)]\nenum Mode {\n    /// Dropped skipped value doc.\n    #[value(skip)]\n    Hidden,\n}\n",
            3,
        ),
        (
            "two_line_panic_note",
            "crates/rimz/src/a.rs",
            "fn f(x: Option<u8>) {\n    // line one\n    // line two\n    let _ = x.unwrap();\n}\n",
            2,
        ),
        (
            "above_plus_trailing_panic_note",
            "crates/rimz/src/a.rs",
            "fn f(x: Option<u8>) {\n    // above\n    let _ = x.unwrap(); // trailing\n}\n",
            2,
        ),
        (
            "note_beside_test_file_unwrap",
            "crates/rimz/src/a_tests.rs",
            "fn t(x: Option<u8>) {\n    // narration\n    let _ = x.unwrap();\n}\n",
            2,
        ),
        (
            "note_beside_integration_test_unwrap",
            "crates/rimz/tests/integration/a.rs",
            "fn t(x: Option<u8>) {\n    // narration\n    let _ = x.unwrap();\n}\n",
            2,
        ),
        (
            "note_beside_cfg_test_unwrap",
            "crates/rimz/src/a.rs",
            "#[cfg(test)]\nmod tests {\n    fn t(x: Option<u8>) {\n        // narration\n        let _ = x.unwrap();\n    }\n}\n",
            4,
        ),
        (
            "note_beside_test_fn_unwrap",
            "crates/rimz/src/a.rs",
            "#[test]\nfn t() {\n    // narration\n    let _ = Some(1).unwrap();\n}\n",
            3,
        ),
        (
            "note_beside_tokio_test_unwrap",
            "crates/rimz/src/a.rs",
            "#[tokio::test]\nasync fn t() {\n    // narration\n    let _ = Some(1).unwrap();\n}\n",
            3,
        ),
        (
            "note_beside_cfg_test_fn_unwrap",
            "crates/rimz/src/a.rs",
            "#[cfg(test)]\nfn helper(x: Option<u8>) {\n    // narration\n    let _ = x.unwrap();\n}\n",
            3,
        ),
        (
            "note_beside_cfg_test_impl_unwrap",
            "crates/rimz/src/a.rs",
            "#[cfg(test)]\nimpl A {\n    fn helper(x: Option<u8>) {\n        // narration\n        let _ = x.unwrap();\n    }\n}\n",
            4,
        ),
        (
            "note_beside_cfg_test_method_unwrap",
            "crates/rimz/src/a.rs",
            "impl A {\n    #[cfg(test)]\n    fn helper(x: Option<u8>) {\n        // narration\n        let _ = x.unwrap();\n    }\n}\n",
            4,
        ),
        (
            "note_beside_cfg_test_trait_method_unwrap",
            "crates/rimz/src/a.rs",
            "trait T {\n    #[cfg(test)]\n    fn helper(x: Option<u8>) {\n        // narration\n        let _ = x.unwrap();\n    }\n}\n",
            4,
        ),
        (
            "note_beside_cfg_test_const_unwrap",
            "crates/rimz/src/a.rs",
            "#[cfg(test)]\nconst X: u8 = {\n    // narration\n    Some(1).unwrap()\n};\n",
            3,
        ),
        (
            "note_beside_cfg_test_static_unwrap",
            "crates/rimz/src/a.rs",
            "#[cfg(test)]\nstatic X: std::sync::LazyLock<u8> = std::sync::LazyLock::new(|| {\n    // narration\n    Some(1).unwrap()\n});\n",
            3,
        ),
        (
            "note_above_no_panic",
            "crates/rimz/src/a.rs",
            "fn f(x: Option<u8>) {\n    // narration\n    let _ = x.unwrap_or(0);\n}\n",
            2,
        ),
        (
            "note_above_string_holding_unwrap",
            "crates/rimz/src/a.rs",
            "fn f() {\n    // narration\n    let _ = \"x.unwrap()\";\n}\n",
            2,
        ),
        (
            "note_above_if_block_with_nested_unwrap",
            "crates/rimz/src/a.rs",
            "fn f(b: bool, x: Option<u8>) {\n    // explains block\n    if b {\n        let _ = x.unwrap();\n    }\n}\n",
            2,
        ),
        (
            "note_above_multiline_let_else",
            "crates/rimz/src/a.rs",
            "fn f(x: Option<u8>) -> u8 {\n    // above let-else\n    let Some(v) = x else {\n        unreachable!();\n    };\n    v\n}\n",
            2,
        ),
        (
            "note_above_block_match_arm",
            "crates/rimz/src/a.rs",
            "fn f(x: u8) -> u8 {\n    match x {\n        0 => 1,\n        // above block arm\n        _ => {\n            unreachable!();\n        }\n    }\n}\n",
            4,
        ),
        (
            "note_above_macro_rules_with_unwrap",
            "crates/rimz/src/a.rs",
            "// above macro_rules\nmacro_rules! m {\n    () => {\n        let _ = x.unwrap();\n    };\n}\n",
            1,
        ),
        (
            "safety_away_from_unsafe",
            "crates/rimz/src/a.rs",
            "fn f() {\n    // SAFETY: nothing unsafe here.\n    let _ = 1;\n}\n",
            2,
        ),
        (
            "safety_separated_by_blank_line",
            "crates/rimz/src/a.rs",
            "fn f(p: *const u8) {\n    // SAFETY: blank line breaks adjacency.\n\n    let _ = unsafe { *p };\n}\n",
            2,
        ),
        (
            "safety_above_unwrap_without_unsafe",
            "crates/rimz/src/a.rs",
            "fn f(x: Option<u8>) {\n    // SAFETY: not an unsafe site.\n    let _ = x.unwrap();\n}\n",
            2,
        ),
        (
            "marker_in_wrong_file",
            "crates/rimz/src/other.rs",
            "fn f(b: &B) {\n    // rimz-invariant: run-failure-capture\n    b.capture_pane();\n}\n",
            2,
        ),
        (
            "marker_away_from_capture_call",
            "crates/rimz/src/cli/supervised/pane.rs",
            "fn f() {\n    // rimz-invariant: run-failure-capture\n    let _ = 1;\n}\n",
            2,
        ),
        (
            "doc_inside_macro_rules",
            "crates/rimz/src/a.rs",
            "macro_rules! m {\n    () => {\n        /// Macro doc.\n        pub struct Generated;\n    };\n}\n",
            3,
        ),
    ];

    for (label, relative, source, expected_line) in cases {
        let root = temp_repo_root(&format!("comments-reject-{label}"));
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, source).unwrap();

        let err = comments::ensure_no_disallowed_comments(&root, std::slice::from_ref(&path))
            .expect_err(&format!("case `{label}` must be rejected"))
            .to_string();
        assert!(
            err.contains(&format!("{relative}:{expected_line}")),
            "case `{label}` missing `{relative}:{expected_line}` in:\n{err}"
        );
        assert!(
            err.contains("Where knowledge lives") && err.contains("AGENTS.md"),
            "case `{label}` missing AGENTS.md pointer in:\n{err}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn comment_check_area_directory_skips_covered_files_and_validates_entries() {
    let root = temp_repo_root("comments-areas");
    let skipped_dir_file = root.join("crates/rimz/src/skipped/a.rs");
    let sibling_unskipped = root.join("crates/rimz/src/skipped_extra.rs");
    let skipped_exact = root.join("xtask/src/one.rs");
    let clean = root.join("crates/rimz-presence-zellij/src/lib.rs");
    for path in [
        &skipped_dir_file,
        &sibling_unskipped,
        &skipped_exact,
        &clean,
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::write(&skipped_dir_file, "// dirty in skipped dir\nfn a() {}\n").unwrap();
    std::fs::write(&skipped_exact, "// dirty exact file\nfn b() {}\n").unwrap();
    std::fs::write(&sibling_unskipped, "// dirty sibling\nfn c() {}\n").unwrap();
    std::fs::write(&clean, "fn d() {}\n").unwrap();

    let areas = root.join(".config/comment-cleanup");
    std::fs::create_dir_all(&areas).unwrap();
    std::fs::write(
        areas.join("001-part.txt"),
        "crates/rimz/src/skipped\nxtask/src/one.rs\n",
    )
    .unwrap();

    let files = [
        skipped_dir_file.clone(),
        sibling_unskipped.clone(),
        skipped_exact.clone(),
        clean.clone(),
    ];
    let err = comments::ensure_no_disallowed_comments(&root, &files)
        .expect_err("sibling outside skipped dir must still be checked")
        .to_string();
    assert!(
        err.contains("crates/rimz/src/skipped_extra.rs:1"),
        "expected sibling violation:\n{err}"
    );
    assert!(
        !err.contains("crates/rimz/src/skipped/a.rs"),
        "covered directory file must be skipped:\n{err}"
    );
    assert!(
        !err.contains("xtask/src/one.rs"),
        "covered exact file must be skipped:\n{err}"
    );

    std::fs::write(&sibling_unskipped, "fn c() {}\n").unwrap();
    comments::ensure_no_disallowed_comments(&root, &files).unwrap();

    std::fs::write(areas.join("002-missing.txt"), "crates/rimz/src/nope.rs\n").unwrap();
    let err = comments::ensure_no_disallowed_comments(&root, &files)
        .expect_err("path covering no tracked Rust file must fail")
        .to_string();
    assert!(
        err.contains("002-missing.txt:1") && err.contains("crates/rimz/src/nope.rs"),
        "{err}"
    );
    std::fs::remove_file(areas.join("002-missing.txt")).unwrap();

    std::fs::write(
        areas.join("002-overlap.txt"),
        "crates/rimz/src/skipped/a.rs\n",
    )
    .unwrap();
    let err = comments::ensure_no_disallowed_comments(&root, &files)
        .expect_err("overlapping area lines must fail")
        .to_string();
    assert!(err.contains("002-overlap.txt:1"), "{err}");
    std::fs::remove_file(areas.join("002-overlap.txt")).unwrap();

    std::fs::write(areas.join("002-empty.txt"), "").unwrap();
    let err = comments::ensure_no_disallowed_comments(&root, &files)
        .expect_err("empty area file must fail")
        .to_string();
    assert!(err.contains("002-empty.txt"), "{err}");
    std::fs::remove_file(areas.join("002-empty.txt")).unwrap();

    std::fs::write(
        areas.join("002-bad.txt"),
        "crates/rimz/src/skipped_extra.rs # note\n",
    )
    .unwrap();
    let err = comments::ensure_no_disallowed_comments(&root, &files)
        .expect_err("line with extra text must fail")
        .to_string();
    assert!(
        err.contains("002-bad.txt:1") && err.contains("covers no tracked in-scope Rust file"),
        "{err}"
    );
    std::fs::remove_file(areas.join("002-bad.txt")).unwrap();

    std::fs::write(areas.join("002-blank.txt"), "\n").unwrap();
    let err = comments::ensure_no_disallowed_comments(&root, &files)
        .expect_err("blank line must fail")
        .to_string();
    assert!(
        err.contains("002-blank.txt:1") && err.contains("covers no tracked in-scope Rust file"),
        "{err}"
    );
    std::fs::remove_file(areas.join("002-blank.txt")).unwrap();

    std::fs::remove_file(areas.join("001-part.txt")).unwrap();
    let err = comments::ensure_no_disallowed_comments(&root, &files)
        .expect_err("empty area directory skips nothing")
        .to_string();
    assert!(
        err.contains("crates/rimz/src/skipped/a.rs:1") && err.contains("xtask/src/one.rs:1"),
        "{err}"
    );

    std::fs::remove_dir_all(root).unwrap();
}

fn seed_trust_coverage_repo(root: &Path) -> Vec<PathBuf> {
    let files: &[(&str, &str)] = &[
        (
            "crates/rimz/src/config/project_file.rs",
            r#"
#[derive(Default, Deserialize)]
pub(super) struct ProjectFile {
    agents: ProjectAgents,
    profiles: Option<toml::Value>,
    subagents: Option<ProjectSubagents>,
    pub(super) lsp: Option<ProjectLsp>,
    tasks: Option<toml::Value>,
    accounts: Option<ProjectAccounts>,
    packs: Option<ProjectPacks>,
}
#[derive(Default, Deserialize)]
struct ProjectAgentEntry {
    name: String,
    env: BTreeMap<String, String>,
}
#[derive(Default)]
struct ProjectAccounts;
impl<'de> Deserialize<'de> for ProjectAccounts {
    fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> { Ok(Self) }
}
struct AccountValue;
impl<'de> Deserialize<'de> for AccountValue {
    fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> { Ok(Self) }
}
#[derive(Default)]
struct ProjectAgents;
impl<'de> Deserialize<'de> for ProjectAgents {
    fn deserialize<D: Deserializer<'de>>(_: D) -> Result<Self, D::Error> { Ok(Self) }
}
#[derive(Default, Deserialize)]
struct ProjectAgentsTable {
    teams: Option<toml::Value>,
}
#[derive(Default, Deserialize)]
struct ProjectSubagents {
    profiles: Option<toml::Value>,
}
#[derive(Default, Deserialize)]
pub(super) struct ProjectLsp {
    pub(super) servers: BTreeMap<String, LspServerConfig>,
}
#[derive(Default, Deserialize)]
struct ProjectPacks {
    expect: Option<toml::Value>,
}
"#,
        ),
        (
            "crates/rimz/src/packs/mod.rs",
            "pub enum ItemType { Agents, Subagents, Teams, Traits, Skills, Workflows }\n",
        ),
        (
            "crates/rimz/src/trust/item.rs",
            r#"
pub enum ItemKind { Agent, Subagent, Team, Trait, Workflow, Task, Lsp, Env, Account }
impl ItemKind {
    pub const ALL: [Self; 9] = [Self::Agent, Self::Subagent, Self::Team, Self::Trait, Self::Workflow, Self::Task, Self::Lsp, Self::Env, Self::Account];
    pub const CONFIG_KINDS: [Self; 4] = [Self::Task, Self::Lsp, Self::Env, Self::Account];
    pub const DEFINITION_KINDS: [Self; 4] = [Self::Agent, Self::Subagent, Self::Team, Self::Trait];
    pub(super) const fn from_definition_item_type(item_type: crate::packs::ItemType) -> Option<Self> {
        match item_type {
            crate::packs::ItemType::Agents => Some(Self::Agent),
            crate::packs::ItemType::Subagents => Some(Self::Subagent),
            crate::packs::ItemType::Teams => Some(Self::Team),
            crate::packs::ItemType::Traits => Some(Self::Trait),
            crate::packs::ItemType::Skills | crate::packs::ItemType::Workflows => None,
        }
    }
}
"#,
        ),
        (
            "crates/rimz/src/config/definitions/mod.rs",
            r#"
pub(crate) fn repo_definition_files() {
    let _ = [
        crate::packs::ItemType::Agents,
        crate::packs::ItemType::Subagents,
        crate::packs::ItemType::Teams,
        crate::packs::ItemType::Traits,
    ];
}
"#,
        ),
        (
            "crates/rimz/src/trust.rs",
            "pub(super) const WORKFLOW_SCRIPT: &str = \"workflow.js\";\n",
        ),
        (
            "crates/rimz/src/packs/workflows.rs",
            r#"
const SCRIPT: &str = "workflow.js";
impl InstalledWorkflows {
    pub(crate) fn from_packs() {
        let _ = (workflow_spec_file(&path), path.join(SCRIPT));
    }
}
"#,
        ),
        (
            "crates/rimz/src/trust/scan.rs",
            r#"
pub(super) fn extract_config_kind(doc: &toml::Value, kind: ItemKind) {
    match kind {
        ItemKind::Task => { let _ = doc.get("tasks"); }
        ItemKind::Lsp => { let _ = (doc.get("lsp"), doc.get("servers")); }
        ItemKind::Env => { let _ = doc.get("agents"); }
        ItemKind::Account => { let _ = doc.get("accounts"); }
        _ => {}
    }
}
fn merge_agent_env_tables(table: &toml::Value) {
    let _ = (table.get("name"), table.get("env"));
}
fn probe_workflow_claim(dir: &Path) {
    let _ = (workflow_spec_file(dir), dir.join(WORKFLOW_SCRIPT));
}
"#,
        ),
        (
            "crates/rimz/src/trust/tests.rs",
            r#"
#[test]
fn every_item_kind_enters_hash_drifts_on_edit_and_isolates_siblings() {
    for _ in ItemKind::ALL {}
}
#[test]
fn every_item_kind_and_field_variation_produces_distinct_digests() {}
"#,
        ),
        ("crates/rimz/src/config/effective.rs", ""),
        ("crates/rimz/src/config/trust_review.rs", ""),
        ("crates/rimz/src/config/definitions/project.rs", ""),
        ("crates/rimz/src/harness/schedule/config_edit.rs", ""),
        ("crates/rimz/src/launcher/lsp_admission.rs", ""),
        ("crates/rimz/src/room/judgment.rs", ""),
    ];
    let mut tracked = Vec::new();
    for (rel, body) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        tracked.push(path);
    }
    tracked
}

#[test]
fn trust_coverage_gate_enforces_schema_namespaces_readers_and_tests() {
    let root = temp_repo_root("trust-coverage-gate");
    let mut files = seed_trust_coverage_repo(&root);
    trust::ensure_trust_covers_repo_inputs(&root, &files).unwrap();

    let project_file = root.join("crates/rimz/src/config/project_file.rs");
    let orig_project_file = std::fs::read_to_string(&project_file).unwrap();
    std::fs::write(
        &project_file,
        orig_project_file.replace(
            "packs: Option<ProjectPacks>,",
            "packs: Option<ProjectPacks>,\n    hooks: Option<toml::Value>,",
        ),
    )
    .unwrap();
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("unmapped ProjectFile field must fail")
        .to_string();
    assert!(err.contains("ProjectFile::hooks"), "{err}");
    std::fs::write(&project_file, &orig_project_file).unwrap();

    let packs_mod = root.join("crates/rimz/src/packs/mod.rs");
    let orig_packs = std::fs::read_to_string(&packs_mod).unwrap();
    std::fs::write(
        &packs_mod,
        "pub enum ItemType { Agents, Subagents, Teams, Traits, Skills, Workflows, Hooks }\n",
    )
    .unwrap();
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("unmapped ItemType variant must fail")
        .to_string();
    assert!(err.contains("ItemType") && err.contains("Hooks"), "{err}");
    std::fs::write(&packs_mod, &orig_packs).unwrap();

    let scan = root.join("crates/rimz/src/trust/scan.rs");
    let orig_scan = std::fs::read_to_string(&scan).unwrap();
    std::fs::write(&scan, orig_scan.replace("doc.get(\"accounts\")", "()")).unwrap();
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("missing config extraction key must fail")
        .to_string();
    assert!(
        err.contains("ItemKind::Account") && err.contains("accounts"),
        "{err}"
    );
    std::fs::write(&scan, &orig_scan).unwrap();

    let workflows = root.join("crates/rimz/src/packs/workflows.rs");
    let orig_workflows = std::fs::read_to_string(&workflows).unwrap();
    std::fs::write(
        &workflows,
        orig_workflows.replace("\"workflow.js\"", "\"workflow.ts\""),
    )
    .unwrap();
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("drifted workflow script constant must fail")
        .to_string();
    assert!(err.contains("WORKFLOW_SCRIPT"), "{err}");
    std::fs::write(&workflows, &orig_workflows).unwrap();

    let rogue = root.join("crates/rimz/src/cli/rogue.rs");
    std::fs::create_dir_all(rogue.parent().unwrap()).unwrap();
    std::fs::write(
        &rogue,
        format!(
            "fn bypass(p: &Path) {{ let _ = p.{}; }}\n",
            concat!("join(\".rimz/", "config.toml\")")
        ),
    )
    .unwrap();
    files.push(rogue.clone());
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("unallowlisted raw repo reader must fail")
        .to_string();
    assert!(err.contains("rogue.rs:1"), "{err}");
    std::fs::write(
        &rogue,
        format!(
            "fn ok() {{}}\nmod tests {{\n    fn f(p: &Path) {{ let _ = p.{}; }}\n}}\n",
            concat!("join(\".rimz/", "config.toml\")")
        ),
    )
    .unwrap();
    trust::ensure_trust_covers_repo_inputs(&root, &files).unwrap();

    let trust_tests = root.join("crates/rimz/src/trust/tests.rs");
    let orig_tests = std::fs::read_to_string(&trust_tests).unwrap();
    std::fs::write(
        &trust_tests,
        orig_tests.replace("for _ in ItemKind::ALL {}", ""),
    )
    .unwrap();
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("coverage test without ItemKind::ALL must fail")
        .to_string();
    assert!(err.contains("ItemKind::ALL"), "{err}");
    std::fs::write(&trust_tests, &orig_tests).unwrap();

    trust::ensure_trust_covers_repo_inputs(&root, &files).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn trust_coverage_gate_catches_split_rimz_joins_and_raw_definition_helpers() {
    let root = temp_repo_root("trust-coverage-gate-split-joins");
    let mut files = seed_trust_coverage_repo(&root);
    let rogue = root.join("crates/rimz/src/cli/rogue.rs");
    std::fs::create_dir_all(rogue.parent().unwrap()).unwrap();
    files.push(rogue.clone());

    for (label, source) in [
        (
            "single-line split join",
            "fn f(p: &Path) { let _ = p.join(\".rimz\").join(\"config.toml\"); }\n",
        ),
        (
            "multi-line split join",
            "fn f(p: &Path) {\n    let _ = p\n        .join(\".rimz\")\n        .join(\"workflows\");\n}\n",
        ),
        (
            "local-binding split join",
            "fn f(p: &Path) {\n    let dot_rimz = p.join(\".rimz\");\n    let _ = dot_rimz.join(\"agents\");\n}\n",
        ),
        (
            "local-binding push",
            "fn f(p: &Path) {\n    let mut dot_rimz = p.join(\".rimz\");\n    dot_rimz.push(\"skills\");\n}\n",
        ),
        (
            "unallowlisted repo_dot_rimz call",
            "fn f(p: &Path) { let _ = crate::config::definitions::repo_dot_rimz(p, p); }\n",
        ),
        (
            "unallowlisted repo_definition_files call",
            "fn f(p: &Path) { let _ = repo_definition_files(p, p); }\n",
        ),
        (
            "format macro expression argument",
            "fn f(p: &Path) { let _ = format!(\"{}\", p.join(\".rimz/config.toml\").display()); }\n",
        ),
        (
            "vec macro expression argument",
            "fn f(p: &Path) { let _ = vec![p.join(\".rimz/workflows\")]; }\n",
        ),
        (
            "macro expression using dot_rimz local",
            "fn f(p: &Path) {\n    let dot_rimz = p.join(\".rimz\");\n    let _ = format!(\"{}\", dot_rimz.join(\"agents\").display());\n}\n",
        ),
        (
            "non-comma-expr macro fallback join",
            "fn f(p: &Path) { let _ = vec![p.join(\".rimz/workflows\"); 2]; }\n",
        ),
        (
            "non-comma-expr macro fallback raw reader call",
            "fn f(p: &Path) { custom_macro!(raw => read_repo_config_text(p, p)); }\n",
        ),
        (
            "impl associated const",
            "struct C;\nimpl C {\n    const REL: &str = \".rimz/config.toml\";\n}\n",
        ),
        (
            "trait associated const",
            "trait T {\n    const REL: &str = \".rimz/workflows\";\n}\n",
        ),
    ] {
        std::fs::write(&rogue, source).unwrap();
        let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
            .expect_err(&format!("{label} must fail"))
            .to_string();
        assert!(err.contains("rogue.rs:"), "{label}: {err}");
    }

    std::fs::write(
        &rogue,
        "fn ok(p: &Path) {\n\
             let _ = p.join(\".rimz\");\n\
             let _ = p.join(\".rimz\").join(\"team\");\n\
             let _ = p.join(\".rimz\").join(\"mods\").join(\"claude\");\n\
         }\n\
         #[cfg(test)]\n\
         mod unit_tests {\n\
             fn f(p: &Path) { let _ = p.join(\".rimz\").join(\"config.toml\"); }\n\
         }\n",
    )
    .unwrap();
    trust::ensure_trust_covers_repo_inputs(&root, &files).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn trust_coverage_gate_enforces_exact_definition_and_config_kind_sets() {
    let root = temp_repo_root("trust-coverage-gate-exact-sets");
    let files = seed_trust_coverage_repo(&root);
    trust::ensure_trust_covers_repo_inputs(&root, &files).unwrap();

    let defs_mod = root.join("crates/rimz/src/config/definitions/mod.rs");
    let orig_defs = std::fs::read_to_string(&defs_mod).unwrap();
    std::fs::write(
        &defs_mod,
        orig_defs.replace(
            "crate::packs::ItemType::Traits,",
            "crate::packs::ItemType::Traits,\n        crate::packs::ItemType::Skills,",
        ),
    )
    .unwrap();
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("extra ItemType in repo_definition_files must fail")
        .to_string();
    assert!(
        err.contains("repo_definition_files") && err.contains("Skills"),
        "{err}"
    );
    std::fs::write(&defs_mod, &orig_defs).unwrap();

    let item_rs = root.join("crates/rimz/src/trust/item.rs");
    let orig_item = std::fs::read_to_string(&item_rs).unwrap();
    std::fs::write(
        &item_rs,
        orig_item.replace(
            "crate::packs::ItemType::Skills | crate::packs::ItemType::Workflows => None,",
            "crate::packs::ItemType::Skills => None,\n            crate::packs::ItemType::Workflows => Some(Self::Workflow),",
        ),
    )
    .unwrap();
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("non-definition ItemType mapped to Some must fail")
        .to_string();
    assert!(
        err.contains("from_definition_item_type") && err.contains("Workflows"),
        "{err}"
    );
    std::fs::write(&item_rs, &orig_item).unwrap();

    std::fs::write(
        &item_rs,
        orig_item
            .replace("Env, Account }", "Env, Account, Hook }")
            .replace(
                "pub const ALL: [Self; 9] = [Self::Agent, Self::Subagent, Self::Team, Self::Trait, Self::Workflow, Self::Task, Self::Lsp, Self::Env, Self::Account];",
                "pub const ALL: [Self; 10] = [Self::Agent, Self::Subagent, Self::Team, Self::Trait, Self::Workflow, Self::Task, Self::Lsp, Self::Env, Self::Account, Self::Hook];",
            )
            .replace(
                "pub const CONFIG_KINDS: [Self; 4] = [Self::Task, Self::Lsp, Self::Env, Self::Account];",
                "pub const CONFIG_KINDS: [Self; 5] = [Self::Task, Self::Lsp, Self::Env, Self::Account, Self::Hook];",
            ),
    )
    .unwrap();
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("unextracted ItemKind in CONFIG_KINDS must fail")
        .to_string();
    assert!(err.contains("Hook"), "{err}");
    std::fs::write(&item_rs, &orig_item).unwrap();

    let scan_rs = root.join("crates/rimz/src/trust/scan.rs");
    let orig_scan = std::fs::read_to_string(&scan_rs).unwrap();
    std::fs::write(
        &scan_rs,
        orig_scan.replace("_ => {}", "ItemKind::Agent => {}\n        _ => {}"),
    )
    .unwrap();
    let err = trust::ensure_trust_covers_repo_inputs(&root, &files)
        .expect_err("non-config ItemKind arm in extract_config_kind must fail")
        .to_string();
    assert!(
        err.contains("extract_config_kind") && err.contains("Agent"),
        "{err}"
    );
    std::fs::write(&scan_rs, &orig_scan).unwrap();

    trust::ensure_trust_covers_repo_inputs(&root, &files).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn trust_review_privilege_gate_enforces_extraction_rendering_and_tests() {
    trust::ensure_trust_review_surfaces_show_privilege(&repo_root()).unwrap();

    let root = temp_repo_root("trust-review-privilege-gate");
    let seed = [
        (
            "crates/rimz/src/trust.rs",
            r#"
fn assemble_report() {
    attach_item_privileges();
}
"#,
        ),
        (
            "crates/rimz/src/cli/trust.rs",
            r#"
struct ItemReportJson {
    state: String,
    diff: Option<String>,
    privilege: Option<String>,
}
fn print_json_report() {
    let _ = ItemReportJson {
        state: String::new(),
        diff: None,
        privilege: None,
    };
}
fn render_items() {
    render_item_privilege();
    render_item_diff();
}
fn print_project_report() {
    render_items();
}
fn offer_inline_grant() {
    render_items();
}
#[cfg(test)]
mod tests {
    #[test]
    fn item_rendering_displays_privilege_details_and_escapes_hostile_strings() {}
}
"#,
        ),
        (
            "crates/rimz/src/cli/room/mod.rs",
            r#"
fn write_project_trust_offer_to() {
    render_items();
}
"#,
        ),
        (
            "crates/rimz/src/trust/tests.rs",
            r#"
#[test]
fn privilege_extraction_covers_agents_subagents_teams_traits_and_workflows() {}
#[test]
fn privilege_extraction_covers_tasks_lsp_env_account_and_uncomputed_items() {}
"#,
        ),
        (
            "crates/rimz/tests/integration/trust.rs",
            r#"
#[test]
fn trust_review_shows_privilege_in_human_and_json_without_refusing_or_leaking_env_values() {}
"#,
        ),
    ];
    for (rel, body) in seed {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
    }

    trust::ensure_trust_review_surfaces_show_privilege(&root).unwrap();

    let trust_rs = root.join("crates/rimz/src/trust.rs");
    let orig_trust_rs = std::fs::read_to_string(&trust_rs).unwrap();
    std::fs::write(
        &trust_rs,
        orig_trust_rs.replace("attach_item_privileges();", ""),
    )
    .unwrap();
    let err = trust::ensure_trust_review_surfaces_show_privilege(&root)
        .expect_err("dropping attach_item_privileges must fail")
        .to_string();
    assert!(err.contains("attach_item_privileges"), "{err}");
    std::fs::write(&trust_rs, &orig_trust_rs).unwrap();

    let cli_trust = root.join("crates/rimz/src/cli/trust.rs");
    let orig_cli_trust = std::fs::read_to_string(&cli_trust).unwrap();

    std::fs::write(
        &cli_trust,
        orig_cli_trust
            .replace("    privilege: Option<String>,\n", "")
            .replace("        privilege: None,\n", ""),
    )
    .unwrap();
    let err = trust::ensure_trust_review_surfaces_show_privilege(&root)
        .expect_err("dropping ItemReportJson::privilege must fail")
        .to_string();
    assert!(
        err.contains("ItemReportJson") && err.contains("privilege"),
        "{err}"
    );

    std::fs::write(
        &cli_trust,
        orig_cli_trust.replace("render_item_privilege();", ""),
    )
    .unwrap();
    let err = trust::ensure_trust_review_surfaces_show_privilege(&root)
        .expect_err("dropping render_item_privilege must fail")
        .to_string();
    assert!(err.contains("render_item_privilege"), "{err}");

    std::fs::write(
        &cli_trust,
        orig_cli_trust.replace("render_item_diff();", ""),
    )
    .unwrap();
    let err = trust::ensure_trust_review_surfaces_show_privilege(&root)
        .expect_err("dropping render_item_diff must fail")
        .to_string();
    assert!(err.contains("render_item_diff"), "{err}");

    std::fs::write(
        &cli_trust,
        orig_cli_trust.replace(
            "fn offer_inline_grant() {\n    render_items();\n}",
            "fn offer_inline_grant() {}",
        ),
    )
    .unwrap();
    let err = trust::ensure_trust_review_surfaces_show_privilege(&root)
        .expect_err("bypassing render_items in offer_inline_grant must fail")
        .to_string();
    assert!(err.contains("offer_inline_grant"), "{err}");
    std::fs::write(&cli_trust, &orig_cli_trust).unwrap();

    let room_mod = root.join("crates/rimz/src/cli/room/mod.rs");
    let orig_room_mod = std::fs::read_to_string(&room_mod).unwrap();
    std::fs::write(&room_mod, "fn write_project_trust_offer_to() {}\n").unwrap();
    let err = trust::ensure_trust_review_surfaces_show_privilege(&root)
        .expect_err("bypassing render_items in room birth offer must fail")
        .to_string();
    assert!(err.contains("write_project_trust_offer_to"), "{err}");
    std::fs::write(&room_mod, &orig_room_mod).unwrap();

    let integration_trust = root.join("crates/rimz/tests/integration/trust.rs");
    let orig_integration = std::fs::read_to_string(&integration_trust).unwrap();
    std::fs::write(&integration_trust, "").unwrap();
    let err = trust::ensure_trust_review_surfaces_show_privilege(&root)
        .expect_err("deleting privilege integration test must fail")
        .to_string();
    assert!(
        err.contains(
            "trust_review_shows_privilege_in_human_and_json_without_refusing_or_leaking_env_values"
        ),
        "{err}"
    );
    std::fs::write(&integration_trust, &orig_integration).unwrap();

    trust::ensure_trust_review_surfaces_show_privilege(&root).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

fn seed_display_kind_adapters(root: &Path) -> Vec<PathBuf> {
    let specs = [
        ("codex", "codex", "&[]"),
        ("claude", "claude", "&[]"),
        ("pi", "pi", "&[]"),
        ("opencode", "opencode", "&[]"),
        ("antigravity", "antigravity", "&[\"agy\"]"),
    ];
    let mut paths = Vec::new();
    for (dir, kind, aliases) in specs {
        let path = root.join(format!("crates/rimz/src/agents/adapters/{dir}/mod.rs"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "static SPEC: AgentSpec = AgentSpec {{ kind: \"{kind}\", aliases: {aliases} }};\n"
            ),
        )
        .unwrap();
        paths.push(path);
    }
    paths
}

#[test]
fn display_agent_kind_decisions_reject_new_branches_and_skip_non_runtime() {
    let root = temp_repo_root("display-kind-decisions");
    let adapters = seed_display_kind_adapters(&root);

    let sidebar_mod = root.join("crates/rimz/src/sidebar/mod.rs");
    let test_support = root.join("crates/rimz/src/sidebar/test_support.rs");
    let scenario_presets = root.join("crates/rimz/src/sidebar/scenario/presets.rs");
    let tests_rs = root.join("crates/rimz/src/sidebar/refresh/tests.rs");
    let app_rs = root.join("crates/rimz/src/sidebar_pane/app.rs");
    let play_live = root.join("crates/rimz/src/sidebar_pane/app/play/live.rs");
    let benign = root.join("crates/rimz/src/sidebar_pane/render/benign.rs");
    let bad_sidebar = root.join("crates/rimz/src/sidebar/refresh/bad.rs");
    let bad_renderer = root.join("crates/rimz/src/sidebar_pane/render/bad.rs");

    for path in [
        &sidebar_mod,
        &test_support,
        &scenario_presets,
        &tests_rs,
        &app_rs,
        &play_live,
        &benign,
        &bad_sidebar,
        &bad_renderer,
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }

    std::fs::write(
        &sidebar_mod,
        "#[cfg(test)]\nmod test_support;\n#[cfg(feature = \"testkit\")]\npub mod scenario;\n",
    )
    .unwrap();
    std::fs::write(
        &test_support,
        "fn fixture() -> &'static str { \"codex\" }\n",
    )
    .unwrap();
    std::fs::write(
        &scenario_presets,
        "fn preset() -> &'static str { \"claude\" }\n",
    )
    .unwrap();
    std::fs::write(&tests_rs, "fn test_codex() { let _ = \"codex\"; }\n").unwrap();
    std::fs::write(&app_rs, "#[cfg(feature = \"testkit\")]\nmod play;\n").unwrap();
    std::fs::write(&play_live, "fn play_codex() { let _ = \"claude\"; }\n").unwrap();
    std::fs::write(
        &benign,
        "/// Doc comment mentioning Codex and Claude.\n\
         fn draw_pipe_pixel_sample() -> f32 {\n\
             let _ = home_series_owner(\"neutral label\");\n\
             let compact = std::f32::consts::PI + std::f32::consts::FRAC_PI_2;\n\
             compact\n\
         }\n\
         #[cfg(test)]\n\
         mod test_support {\n\
             fn codex_inline() { let _ = \"codex\"; }\n\
         }\n\
         #[cfg(any(test, feature = \"testkit\"))]\n\
         fn testkit_codex_helper() { let _ = \"codex\"; }\n",
    )
    .unwrap();

    let mut clean_files = adapters;
    clean_files.extend([
        sidebar_mod.clone(),
        test_support.clone(),
        scenario_presets.clone(),
        tests_rs.clone(),
        app_rs.clone(),
        play_live.clone(),
        benign.clone(),
    ]);
    ensure_no_display_agent_kind_decisions_with(&root, &clean_files, &[]).unwrap();

    for (label, target, body) in [
        (
            "sidebar kind literal",
            &bad_sidebar,
            "fn decide(kind: &str) -> bool { kind == \"codex\" }\n",
        ),
        (
            "sidebar titlecase kind literal",
            &bad_sidebar,
            "fn decide(kind: &str) -> bool { kind.eq_ignore_ascii_case(\"Claude\") }\n",
        ),
        (
            "sidebar alias literal",
            &bad_sidebar,
            "fn decide(kind: &str) -> bool { kind == \"agy\" }\n",
        ),
        (
            "sidebar byte string kind literal",
            &bad_sidebar,
            "fn decide(kind: &[u8]) -> bool { kind == b\"codex\" }\n",
        ),
        (
            "sidebar C string kind literal",
            &bad_sidebar,
            "fn decide(kind: &std::ffi::CStr) -> bool { kind == c\"claude\" }\n",
        ),
        (
            "renderer byte string kind literal in macro",
            &bad_renderer,
            "fn label(kind: &[u8]) -> bool { matches!(kind, b\"pi\") }\n",
        ),
        (
            "sidebar raw provider ident",
            &bad_sidebar,
            "fn r#codex_helper() {}\n",
        ),
        (
            "sidebar snake_case provider ident",
            &bad_sidebar,
            "fn codex_helper() {}\n",
        ),
        (
            "sidebar camel_case compound provider ident",
            &bad_sidebar,
            "struct OpenCodeHelper;\n",
        ),
        (
            "renderer kind literal in macro",
            &bad_renderer,
            "fn label(kind: &str) -> bool { matches!(kind, \"claude\") }\n",
        ),
        (
            "renderer direct home_series call",
            &bad_renderer,
            concat!(
                "fn label(kind: &str) { let _ = ",
                "home_",
                "series(kind); }\n"
            ),
        ),
    ] {
        std::fs::write(target, body).unwrap();
        let mut with_bad = clean_files.clone();
        with_bad.push(target.clone());
        let err = ensure_no_display_agent_kind_decisions_with(&root, &with_bad, &[])
            .expect_err(&format!("{label} must fail"))
            .to_string();
        assert!(
            err.contains(&target.display().to_string()),
            "{label}: expected bad path in error: {err}"
        );
        assert!(
            !err.contains(&tests_rs.display().to_string())
                && !err.contains(&test_support.display().to_string())
                && !err.contains(&scenario_presets.display().to_string())
                && !err.contains(&play_live.display().to_string())
                && !err.contains(&benign.display().to_string()),
            "{label}: non-runtime or benign file flagged: {err}"
        );
    }

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn display_agent_kind_decisions_fail_when_allowlist_entry_is_stale() {
    let root = temp_repo_root("display-kind-stale-allowlist");
    let mut files = seed_display_kind_adapters(&root);

    let file = root.join("crates/rimz/src/sidebar/enrich.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    files.push(file.clone());
    let allowlist = [DisplayKindAllowlistEntry {
        relative_path: "crates/rimz/src/sidebar/enrich.rs",
        item: "RemoteControlServerHealth::for_kind",
        reason: "remote-control server health lookup by kind",
    }];

    std::fs::write(
        &file,
        "struct RemoteControlServerHealth;\n\
         impl RemoteControlServerHealth {\n\
             fn for_kind(&self, kind: &str) -> bool { kind == \"codex\" }\n\
         }\n",
    )
    .unwrap();
    ensure_no_display_agent_kind_decisions_with(&root, &files, &allowlist).unwrap();

    std::fs::write(
        &file,
        "struct RemoteControlServerHealth;\n\
         impl RemoteControlServerHealth {\n\
             fn for_kind(&self, kind: &str) -> bool { kind == \"codex\" }\n\
             fn other(&self, kind: &str) -> bool { kind == \"claude\" }\n\
         }\n",
    )
    .unwrap();
    let outside = ensure_no_display_agent_kind_decisions_with(&root, &files, &allowlist)
        .expect_err("hit outside allowlisted item must fail")
        .to_string();
    assert!(outside.contains(&file.display().to_string()), "{outside}");

    std::fs::write(
        &file,
        "struct RemoteControlServerHealth;\n\
         impl RemoteControlServerHealth {\n\
             fn for_kind(&self, _kind: &str) -> bool { false }\n\
         }\n",
    )
    .unwrap();
    let stale = ensure_no_display_agent_kind_decisions_with(&root, &files, &allowlist)
        .expect_err("stale allowlist entry must fail")
        .to_string();
    assert!(
        stale.contains("stale display kind-decision allowlist entry")
            && stale.contains("RemoteControlServerHealth::for_kind"),
        "{stale}"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn display_agent_kind_allowlist_entry_does_not_cover_inline_module_items() {
    let root = temp_repo_root("display-kind-inline-module");
    let mut files = seed_display_kind_adapters(&root);

    let file = root.join("crates/rimz/src/sidebar/enrich.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    files.push(file.clone());
    let allowlist = [DisplayKindAllowlistEntry {
        relative_path: "crates/rimz/src/sidebar/enrich.rs",
        item: "claude_host_serving",
        reason: "remote-control host liveness predicate for Claude",
    }];

    std::fs::write(
        &file,
        "fn claude_host_serving(kind: &str) -> bool { kind == \"claude\" }\n\
         mod inner {\n\
             fn claude_host_serving(kind: &str) -> bool { kind == \"codex\" }\n\
         }\n",
    )
    .unwrap();
    let shadowed = ensure_no_display_agent_kind_decisions_with(&root, &files, &allowlist)
        .expect_err("same-named item in an inline module must not be exempt")
        .to_string();
    assert!(
        shadowed.contains(&format!("{}:3:", file.display()))
            && !shadowed.contains("stale display kind-decision allowlist entry"),
        "{shadowed}"
    );

    std::fs::write(
        &file,
        "mod inner {\n\
             fn claude_host_serving(kind: &str) -> bool { kind == \"codex\" }\n\
         }\n",
    )
    .unwrap();
    let stale = ensure_no_display_agent_kind_decisions_with(&root, &files, &allowlist)
        .expect_err("an inline-module match must not keep the entry fresh")
        .to_string();
    assert!(
        stale.contains("stale display kind-decision allowlist entry")
            && stale.contains(&format!("{}:2:", file.display())),
        "{stale}"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn display_agent_kind_derivation_reads_tracked_specs_and_rejects_non_literal_kinds() {
    let root = temp_repo_root("display-kind-derivation");
    let mut files = seed_display_kind_adapters(&root);

    let untracked = root.join("crates/rimz/src/agents/adapters/ghost/mod.rs");
    std::fs::create_dir_all(untracked.parent().unwrap()).unwrap();
    std::fs::write(
        &untracked,
        "static SPEC: AgentSpec = AgentSpec { kind: \"ghost\", aliases: &[] };\n",
    )
    .unwrap();
    let sidebar = root.join("crates/rimz/src/sidebar/label.rs");
    std::fs::create_dir_all(sidebar.parent().unwrap()).unwrap();
    std::fs::write(&sidebar, "fn label() -> &'static str { \"ghost\" }\n").unwrap();
    files.push(sidebar.clone());
    ensure_no_display_agent_kind_decisions_with(&root, &files, &[]).unwrap();

    let computed = root.join("crates/rimz/src/agents/adapters/computed/mod.rs");
    std::fs::create_dir_all(computed.parent().unwrap()).unwrap();
    std::fs::write(
        &computed,
        "const KIND: &str = \"computed\";\n\
         static SPEC: AgentSpec = AgentSpec { kind: KIND, aliases: &[] };\n",
    )
    .unwrap();
    files.push(computed.clone());
    let err = ensure_no_display_agent_kind_decisions_with(&root, &files, &[])
        .expect_err("a spec kind that is not a string literal must fail")
        .to_string();
    assert!(
        err.contains(&computed.display().to_string()) && err.contains("not a string literal"),
        "{err}"
    );

    let _ = std::fs::remove_dir_all(root);
}
