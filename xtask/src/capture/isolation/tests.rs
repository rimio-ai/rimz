use super::*;

fn minimal_recipe(credentials_toml: &str) -> Recipe {
    let raw = format!(
        r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"

[credentials]
{credentials_toml}

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
"#
    );
    Recipe::parse(&raw).unwrap()
}

#[test]
fn copy_file_refuses_refresh_token_and_detects_scratch_rotation() {
    let recipe = minimal_recipe(
        r#"
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "copy_file"
dest_root = "provider_home"
dest_rel_path = "auth.json"
scrub_json_fields = ["refresh_token", "refreshToken", "refresh"]
forbid_rotation = true
forbid_logout = true
"#,
    );
    let scenario = &recipe.scenarios[0];
    let tmp = tempfile::tempdir().unwrap();
    let fake_real_home = tmp.path().join("real");
    fs::create_dir_all(&fake_real_home).unwrap();

    let refresh_cred = tmp.path().join("oauth.json");
    fs::write(
        &refresh_cred,
        r#"{"tokens":{"refresh_token":"rot-secret"}}"#,
    )
    .unwrap();
    let mut isolated = IsolatedHome::create(&recipe, Some(scenario), &fake_real_home).unwrap();
    let err = isolated
        .stage_credentials(
            &recipe,
            scenario,
            &refresh_cred,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("refresh"),
        "expected refusal naming refresh field, got: {err:#}"
    );

    let yaml_refresh_cred = tmp.path().join("creds.yaml");
    fs::write(&yaml_refresh_cred, "refresh_token: rot-yaml-secret\n").unwrap();
    let yaml_err = isolated
        .stage_credentials(
            &recipe,
            scenario,
            &yaml_refresh_cred,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap_err();
    assert!(
        yaml_err.to_string().contains("refresh_token"),
        "expected YAML refusal naming refresh_token, got: {yaml_err:#}"
    );

    let api_cred = tmp.path().join("api.json");
    fs::write(&api_cred, r#"{"OPENAI_API_KEY":"demo-api-key-value"}"#).unwrap();
    isolated
        .stage_credentials(
            &recipe,
            scenario,
            &api_cred,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap();
    let copied = isolated.provider_home.join("auth.json");
    assert!(copied.is_file());

    fs::write(&copied, r#"{"OPENAI_API_KEY":"rotated-value"}"#).unwrap();
    let leak_err = isolated.verify_no_leaks(&recipe).unwrap_err();
    assert!(
        leak_err
            .chain()
            .any(|cause| cause.is::<IsolationLeakError>())
            && (leak_err.to_string().contains("modified")
                || leak_err.to_string().contains("rotated")),
        "expected typed scratch credential rotation error, got: {leak_err:#}"
    );
}

#[test]
fn env_file_value_loads_token_and_refuses_refresh_token() {
    let recipe = minimal_recipe(
        r#"
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "env_file_value"
target_env = "DEMO_OAUTH_TOKEN"
scrub_json_fields = ["refresh_token", "refreshToken", "refresh"]
forbid_logout = true
forbidden_scratch_files = [".credentials.json"]
"#,
    );
    let scenario = &recipe.scenarios[0];
    let tmp = tempfile::tempdir().unwrap();
    let fake_real_home = tmp.path().join("real");
    fs::create_dir_all(&fake_real_home).unwrap();

    let oauth_json = tmp.path().join("creds.json");
    fs::write(
        &oauth_json,
        r#"{"claudeAiOauth":{"refreshToken":"rotating-tok"}}"#,
    )
    .unwrap();
    let mut isolated = IsolatedHome::create(&recipe, Some(scenario), &fake_real_home).unwrap();
    let err = isolated
        .stage_credentials(
            &recipe,
            scenario,
            &oauth_json,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("refresh"),
        "expected refusal naming refresh field, got: {err:#}"
    );

    let token_file = tmp.path().join("setup.token");
    fs::write(&token_file, "  demo-setup-token-12345678  \n").unwrap();
    isolated
        .stage_credentials(
            &recipe,
            scenario,
            &token_file,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap();
    assert_eq!(
        isolated
            .cred_env
            .get("DEMO_OAUTH_TOKEN")
            .map(String::as_str),
        Some("demo-setup-token-12345678")
    );
    assert!(
        isolated
            .extra_secrets
            .iter()
            .any(|s| s == "demo-setup-token-12345678")
    );
    assert!(!isolated.provider_home.join(".credentials.json").exists());
}

#[test]
fn leak_ignore_glob_allows_concurrent_noise_but_catches_scratch_marker() {
    let raw = r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
real_home_leak_dirs = [".demo"]
leak_ignore_dirs = ["logs"]
leak_ignore_files = ["daemon-*.sock.lock"]

[credentials]

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
"#;
    let recipe = Recipe::parse(raw).unwrap();
    let scenario = &recipe.scenarios[0];
    let tmp = tempfile::tempdir().unwrap();
    let fake_real_home = tmp.path().join("real");
    let real_demo = fake_real_home.join(".demo");
    fs::create_dir_all(real_demo.join("logs")).unwrap();
    fs::write(real_demo.join("logs/unified.jsonl"), "old-line\n").unwrap();

    let isolated = IsolatedHome::create(&recipe, Some(scenario), &fake_real_home).unwrap();
    fs::write(real_demo.join("daemon-2819693.sock.lock"), "").unwrap();
    fs::write(
        real_demo.join("logs/unified.jsonl"),
        "old-line\n{\"HOME\":\"/home/other\"}\n",
    )
    .unwrap();
    isolated.verify_no_leaks(&recipe).unwrap();

    let marker = isolated
        .scratch_root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    fs::write(
        real_demo.join("logs/unified.jsonl"),
        format!("old-line\n{{\"HOME\":\"/tmp/{marker}/home\"}}\n"),
    )
    .unwrap();
    let err = isolated.verify_no_leaks(&recipe).unwrap_err();
    assert!(
        err.chain().any(|cause| cause.is::<IsolationLeakError>())
            && err.to_string().contains(&marker),
        "expected typed IsolationLeakError naming marker `{marker}`, got: {err:#}"
    );
}

#[test]
fn verify_no_leaks_returns_typed_isolation_leak_error() {
    let raw = r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
real_home_leak_dirs = [".demo"]

[credentials]
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "env_path_in_place"
target_env = "DEMO_AUTH"
forbidden_scratch_files = ["auth.json"]

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
"#;
    let recipe = Recipe::parse(raw).unwrap();
    let scenario = &recipe.scenarios[0];
    let tmp = tempfile::tempdir().unwrap();
    let fake_real_home = tmp.path().join("real");
    let real_demo = fake_real_home.join(".demo");
    fs::create_dir_all(&real_demo).unwrap();
    let cred_file = tmp.path().join("cred.json");
    fs::write(&cred_file, r#"{"auth":"demo-cred-value"}"#).unwrap();

    let mut isolated = IsolatedHome::create(&recipe, Some(scenario), &fake_real_home).unwrap();
    isolated
        .stage_credentials(
            &recipe,
            scenario,
            &cred_file,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap();

    let forbidden = isolated.provider_home.join("auth.json");
    fs::write(&forbidden, "{}").unwrap();
    let err = isolated.verify_no_leaks(&recipe).unwrap_err();
    assert!(
        err.chain().any(|cause| cause.is::<IsolationLeakError>()),
        "forbidden scratch file must raise IsolationLeakError, got: {err:#}"
    );
    fs::remove_file(&forbidden).unwrap();

    fs::write(&cred_file, r#"{"auth":"changed-cred-value"}"#).unwrap();
    let err = isolated.verify_no_leaks(&recipe).unwrap_err();
    assert!(
        err.chain().any(|cause| cause.is::<IsolationLeakError>()),
        "modified credential source must raise IsolationLeakError, got: {err:#}"
    );
    fs::write(&cred_file, r#"{"auth":"demo-cred-value"}"#).unwrap();

    fs::write(real_demo.join("leaked.txt"), "oops").unwrap();
    let err = isolated.verify_no_leaks(&recipe).unwrap_err();
    assert!(
        err.chain().any(|cause| cause.is::<IsolationLeakError>()),
        "real-home modification must raise IsolationLeakError, got: {err:#}"
    );
}

#[test]
fn verify_no_leaks_detects_home_level_regular_file_modification() {
    let raw = r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
real_home_leak_dirs = [".demo", ".demo.json"]

[credentials]

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
"#;
    let recipe = Recipe::parse(raw).unwrap();
    let scenario = &recipe.scenarios[0];
    let tmp = tempfile::tempdir().unwrap();
    let fake_real_home = tmp.path().join("real");
    fs::create_dir_all(&fake_real_home).unwrap();
    let home_file = fake_real_home.join(".demo.json");
    fs::write(&home_file, r#"{"ok":true}"#).unwrap();

    let isolated = IsolatedHome::create(&recipe, Some(scenario), &fake_real_home).unwrap();
    fs::write(&home_file, r#"{"ok":false,"leaked":1}"#).unwrap();
    let err = isolated.verify_no_leaks(&recipe).unwrap_err();
    assert!(
        err.chain().any(|cause| cause.is::<IsolationLeakError>()),
        "home-level regular file leak must raise IsolationLeakError, got: {err:#}"
    );
}

#[test]
fn scratch_root_and_copied_credentials_enforce_0700_0600_and_tmp_pin() {
    let recipe = minimal_recipe(
        r#"
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "copy_file"
dest_root = "provider_home"
dest_rel_path = "auth.json"
forbid_logout = true
"#,
    );
    let scenario = &recipe.scenarios[0];
    let tmp = tempfile::tempdir().unwrap();
    let fake_real_home = tmp.path().join("real");
    fs::create_dir_all(&fake_real_home).unwrap();
    let cred = tmp.path().join("cred.json");
    fs::write(&cred, r#"{"api_key":"secret-value-123456"}"#).unwrap();

    let mut isolated = IsolatedHome::create(&recipe, Some(scenario), &fake_real_home).unwrap();
    assert!(
        isolated.scratch_root.starts_with("/tmp"),
        "ScratchRootKind::Tmp must pin to /tmp, got {}",
        isolated.scratch_root.display()
    );
    let scratch_mode = fs::metadata(&isolated.scratch_root)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let tmux_mode = fs::metadata(&isolated.tmux_tmpdir)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(scratch_mode, 0o700);
    assert_eq!(tmux_mode, 0o700);

    isolated
        .stage_credentials(
            &recipe,
            scenario,
            &cred,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap();
    let cred_mode = fs::metadata(isolated.provider_home.join("auth.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(cred_mode, 0o600);
}

#[test]
fn cleanup_registry_removes_registered_directories() {
    let holder = tempfile::tempdir().unwrap();
    let victim = holder.path().join("registered-dir");
    create_dir_0700(&victim).unwrap();
    fs::write(victim.join("secret.txt"), "data").unwrap();
    register_cleanup_dir(&victim);
    assert!(victim.exists());

    run_registered_cleanup();
    assert!(!victim.exists());
}

#[test]
fn cleanup_registry_kills_registered_child_process_groups() {
    use std::os::unix::process::CommandExt;

    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep 30"])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pgid = i32::try_from(child.id()).unwrap();
    let _guard = CleanupPgidGuard::new(pgid);
    assert!(child.try_wait().unwrap().is_none());

    run_registered_cleanup();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let exited = loop {
        if child.try_wait().unwrap().is_some() {
            break true;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(
        exited,
        "run_registered_cleanup must kill registered child process group {pgid}"
    );
}

#[test]
fn verify_no_leaks_follows_symlinked_configured_root_and_skips_nested_symlinks() {
    let raw = r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"

[isolation]
provider_home_rel = ".demo"
real_home_leak_dirs = [".demo", ".demo.json"]
leak_ignore_dirs = ["logs"]

[credentials]

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
"#;
    let recipe = Recipe::parse(raw).unwrap();
    let scenario = &recipe.scenarios[0];
    let tmp = tempfile::tempdir().unwrap();
    let fake_real_home = tmp.path().join("real");
    let target_demo = tmp.path().join("dotfiles/demo");
    let target_file = tmp.path().join("dotfiles/demo.json");
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&fake_real_home).unwrap();
    fs::create_dir_all(target_demo.join("logs")).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(&target_file, r#"{"ok":true}"#).unwrap();
    fs::write(outside_dir.join("external.txt"), "before").unwrap();

    std::os::unix::fs::symlink(&target_demo, fake_real_home.join(".demo")).unwrap();
    std::os::unix::fs::symlink(&target_file, fake_real_home.join(".demo.json")).unwrap();
    std::os::unix::fs::symlink(&outside_dir, target_demo.join("nested-link")).unwrap();

    let isolated = IsolatedHome::create(&recipe, Some(scenario), &fake_real_home).unwrap();
    fs::write(outside_dir.join("external.txt"), "changed-outside").unwrap();
    isolated
        .verify_no_leaks(&recipe)
        .expect("nested symlink target changes must stay ignored");

    let leaked = target_demo.join("leaked.txt");
    fs::write(&leaked, "oops").unwrap();
    let err = isolated.verify_no_leaks(&recipe).unwrap_err();
    assert!(
        err.chain().any(|cause| cause.is::<IsolationLeakError>()),
        "write inside symlinked configured root must raise IsolationLeakError, got: {err:#}"
    );
    fs::remove_file(&leaked).unwrap();

    let marker = isolated
        .scratch_root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let log_file = target_demo.join("logs/agent.log");
    fs::write(&log_file, format!("touched /tmp/{marker}/home\n")).unwrap();
    let marker_err = isolated.verify_no_leaks(&recipe).unwrap_err();
    assert!(
        marker_err
            .chain()
            .any(|cause| cause.is::<IsolationLeakError>())
            && marker_err.to_string().contains(&marker),
        "marker scan through symlinked root must catch scratch marker, got: {marker_err:#}"
    );
    fs::remove_file(&log_file).unwrap();

    fs::write(&target_file, r#"{"ok":false,"modified":true}"#).unwrap();
    let file_err = isolated.verify_no_leaks(&recipe).unwrap_err();
    assert!(
        file_err
            .chain()
            .any(|cause| cause.is::<IsolationLeakError>())
            && file_err.to_string().contains(".demo.json"),
        "write through symlinked file root must raise IsolationLeakError, got: {file_err:#}"
    );
}

#[test]
fn copy_file_refuses_flow_style_yaml_refresh_token() {
    let recipe = minimal_recipe(
        r#"
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "copy_file"
dest_root = "provider_home"
dest_rel_path = ".credentials.yaml"
scrub_json_fields = ["refresh_token", "refreshToken", "refresh"]
forbid_rotation = true
forbid_logout = true
"#,
    );
    let scenario = &recipe.scenarios[0];
    let tmp = tempfile::tempdir().unwrap();
    let fake_real_home = tmp.path().join("real");
    fs::create_dir_all(&fake_real_home).unwrap();

    let mut isolated = IsolatedHome::create(&recipe, Some(scenario), &fake_real_home).unwrap();

    let flow_yaml = tmp.path().join("flow.yaml");
    fs::write(
        &flow_yaml,
        "version: 1\nrecords:\n  default_grant:\n    payload: {token: \"tok-ok-12345678\", refresh_token: \"rot-flow-secret\"}\n",
    )
    .unwrap();
    let flow_err = isolated
        .stage_credentials(
            &recipe,
            scenario,
            &flow_yaml,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap_err();
    assert!(
        flow_err.to_string().contains("refresh_token"),
        "expected flow-style YAML refusal naming refresh_token, got: {flow_err:#}"
    );

    let multidoc_yaml = tmp.path().join("multi.yaml");
    fs::write(
        &multidoc_yaml,
        "---\nversion: 1\n---\ncredentials: {refreshToken: \"rot-doc2-secret\"}\n",
    )
    .unwrap();
    let multi_err = isolated
        .stage_credentials(
            &recipe,
            scenario,
            &multidoc_yaml,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap_err();
    assert!(
        multi_err.to_string().contains("refreshToken"),
        "expected multi-doc YAML refusal naming refreshToken, got: {multi_err:#}"
    );

    let broken_yaml = tmp.path().join("broken.yaml");
    fs::write(&broken_yaml, "payload: {token: [unclosed\n").unwrap();
    let broken_err = isolated
        .stage_credentials(
            &recipe,
            scenario,
            &broken_yaml,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap_err();
    assert!(
        broken_err.to_string().contains("unparseable"),
        "malformed YAML must fail closed, got: {broken_err:#}"
    );

    let ok_flow_yaml = tmp.path().join("ok-flow.yaml");
    fs::write(
        &ok_flow_yaml,
        "version: 1\nrecords:\n  default_grant:\n    kind: grant\n    payload: {version: 1, token: \"flow-ok-token-9999\", refresh_token: null}\n",
    )
    .unwrap();
    isolated
        .stage_credentials(
            &recipe,
            scenario,
            &ok_flow_yaml,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap();
    assert!(
        isolated
            .extra_secrets
            .iter()
            .any(|secret| secret == "flow-ok-token-9999"),
        "flow-style YAML token must be extracted into extra_secrets: {:?}",
        isolated.extra_secrets
    );
}

#[test]
fn credential_parse_errors_refuse_duplicate_keys_without_leaking_values() {
    let yaml_recipe = minimal_recipe(
        r#"
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "copy_file"
dest_root = "provider_home"
dest_rel_path = ".credentials.yaml"
scrub_json_fields = ["refresh_token", "refreshToken", "refresh"]
forbid_rotation = true
forbid_logout = true
"#,
    );
    let json_recipe = minimal_recipe(
        r#"
env_var = "RIMZ_CAPTURE_DEMO_AUTH"
mode = "copy_file"
dest_root = "provider_home"
dest_rel_path = "auth.json"
scrub_json_fields = ["refresh_token", "refreshToken", "refresh"]
forbid_rotation = true
forbid_logout = true
"#,
    );
    let tmp = tempfile::tempdir().unwrap();
    let fake_real_home = tmp.path().join("real");
    fs::create_dir_all(&fake_real_home).unwrap();

    let mut isolated_yaml = IsolatedHome::create(
        &yaml_recipe,
        Some(&yaml_recipe.scenarios[0]),
        &fake_real_home,
    )
    .unwrap();
    let dup_yaml = tmp.path().join("dup.yaml");
    let yaml_sentinel_a = "sentinel-yaml-dup-alpha-9911";
    let yaml_sentinel_b = "sentinel-yaml-dup-beta-8822";
    fs::write(
        &dup_yaml,
        format!("token: {yaml_sentinel_a}\ntoken: {yaml_sentinel_b}\n"),
    )
    .unwrap();
    let dup_yaml_err = isolated_yaml
        .stage_credentials(
            &yaml_recipe,
            &yaml_recipe.scenarios[0],
            &dup_yaml,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap_err()
        .to_string();
    assert!(
        dup_yaml_err.contains("duplicate key") && dup_yaml_err.contains("line 2"),
        "expected duplicate key + line number, got: {dup_yaml_err}"
    );
    for leaked in [yaml_sentinel_a, yaml_sentinel_b] {
        assert!(
            !dup_yaml_err.contains(leaked),
            "duplicate-key YAML error leaked secret `{leaked}`: {dup_yaml_err}"
        );
    }

    let broken_yaml = tmp.path().join("broken-secret.yaml");
    let broken_sentinel = "sentinel-broken-secret-7733";
    fs::write(
        &broken_yaml,
        format!("payload: {{token: [{broken_sentinel}\n"),
    )
    .unwrap();
    let broken_err = isolated_yaml
        .stage_credentials(
            &yaml_recipe,
            &yaml_recipe.scenarios[0],
            &broken_yaml,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap_err()
        .to_string();
    assert!(
        broken_err.contains("unparseable") && broken_err.contains("line "),
        "expected unparseable + line location, got: {broken_err}"
    );
    assert!(
        !broken_err.contains(broken_sentinel),
        "malformed YAML error leaked secret `{broken_sentinel}`: {broken_err}"
    );

    let mut isolated_json = IsolatedHome::create(
        &json_recipe,
        Some(&json_recipe.scenarios[0]),
        &fake_real_home,
    )
    .unwrap();
    let dup_json = tmp.path().join("dup.json");
    let json_sentinel = "rot-json-duplicate-secret-6644";
    fs::write(
        &dup_json,
        format!(r#"{{"refresh_token":"{json_sentinel}","refresh_token":null}}"#),
    )
    .unwrap();
    let dup_json_err = isolated_json
        .stage_credentials(
            &json_recipe,
            &json_recipe.scenarios[0],
            &dup_json,
            Path::new("/bin/true"),
            Path::new("/bin/true"),
        )
        .unwrap_err()
        .to_string();
    assert!(
        dup_json_err.contains("duplicate key"),
        "duplicate-key JSON must be refused, got: {dup_json_err}"
    );
    assert!(
        !dup_json_err.contains(json_sentinel),
        "duplicate-key JSON error leaked secret `{json_sentinel}`: {dup_json_err}"
    );
}
