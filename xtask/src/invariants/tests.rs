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
    let elsewhere = root.join("crates/rimz/src/lsp/mod.rs");
    for path in [&server, &cli, &tool, &elsewhere] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "// clean\n").unwrap();
    }
    let files = [server.clone(), cli.clone(), tool.clone(), elsewhere.clone()];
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
    let home_read = "let home = std::env::var_os(\"QWEN_HOME\");\n";
    let snapshot = "let env = std::env::vars_os().collect();\n";
    for source in [
        home_read,
        "let home = std::env::var_os(\"GROK_HOME\");\n",
        "let auth = std::env::var(\"GROK_AUTH_PATH\");\n",
        snapshot,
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
            "    // rimz-invariant: codex-turn-death-confirmation\n",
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
            "MissingElement",
            "MissingOutcome",
            "ProgressByArea",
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
        "    AdapterSupport, SupportLevel,\n",
        "    support_",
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
