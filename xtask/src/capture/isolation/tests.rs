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
