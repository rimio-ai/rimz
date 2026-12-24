//! Integration coverage for `rimz trust {status,grant,revoke}` and per-item
//! change detection.

use assert_cmd::assert::OutputAssertExt;
use predicates::str::contains;
use rimz::harness::launch::{ExecAction, ExecIdentity, ExecRequest, ProviderAccountState};
use rimz::ids::AgentKind;

#[cfg(unix)]
use crate::common::{CommandTimeoutExt, path_with_front, write_env_dump_shim};
use crate::common::{Env, exec_args};

const CLAUDE_ENV_CONFIG: &str = "[[agents]]\nname = \"claude\"\nenv = { RIMZ_TEST = \"1\" }\n";

#[test]
fn empty_dir_grant_is_machine_wide_and_preserves_project_trust() {
    let env = Env::new();
    env.rimz()
        .args(["accounts", "add", "claude", "work"])
        .assert()
        .success();
    env.write_config(&env.project_root, CLAUDE_ENV_CONFIG);
    let dismissal = env
        .rimz_home()
        .join("trust")
        .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str())
        .join("folder-trust-prompt.toml");
    std::fs::create_dir_all(dismissal.parent().unwrap()).unwrap();
    std::fs::write(&dismissal, "declined").unwrap();
    let bin = write_env_dump_shim(&env, "claude");
    let command = || {
        let mut cmd = env.rimz();
        crate::common::hermetic_providers(&env, &mut cmd).env("PATH", &bin);
        cmd
    };
    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = report["empty_dir"]
        .as_array()
        .expect("machine-wide empty-dir rows");
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["state"], "undecided");
        assert_eq!(row["key"], env.rimz_home().join("empty").to_str().unwrap());
        assert_eq!(row["fix"], "run `rimz trust grant --empty-dir`");
    }
    command()
        .args(["trust"])
        .assert()
        .success()
        .stdout(contains("undecided → run `rimz trust grant --empty-dir`\n"));
    command()
        .current_dir(&env.home_root)
        .args(["trust", "grant", "--empty-dir"])
        .assert()
        .success();
    let output = command().args(["trust", "--json"]).output().unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["items"][0]["state"], "new", "{report}");
    for row in report["empty_dir"].as_array().unwrap() {
        assert_eq!(row["state"], "decided");
    }
    assert_eq!(std::fs::read_to_string(dismissal).unwrap(), "declined");
    let items_dir = env
        .rimz_home()
        .join("trust")
        .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str())
        .join("items");
    assert!(!items_dir.exists() || std::fs::read_dir(&items_dir).unwrap().next().is_none());
    command()
        .args(["trust"])
        .assert()
        .success()
        .stdout(contains("empty-dir:"));
}

#[test]
fn empty_dir_grant_kind_filter_does_not_write_claude() {
    let env = Env::new();
    let bin = write_env_dump_shim(&env, "codex");
    write_env_dump_shim(&env, "claude");
    let mut cmd = env.rimz();
    crate::common::hermetic_providers(&env, &mut cmd).env("PATH", &bin);
    let output = cmd
        .current_dir(&env.home_root)
        .args([
            "trust",
            "grant",
            "--empty-dir",
            "--harness",
            "codex",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = report["empty_dir"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "claude")
        .unwrap();
    assert_eq!(row["fix"], "run `rimz trust grant --empty-dir`");
    let mut cmd = env.rimz();
    crate::common::hermetic_providers(&env, &mut cmd).env("PATH", bin);
    cmd.current_dir(&env.home_root)
        .args(["trust", "grant", "--empty-dir", "--harness", "codex"])
        .assert()
        .success()
        .stdout(contains("undecided → run `rimz trust grant --empty-dir`\n"));
    assert!(!env.home_root.join(".claude.json").exists());
    assert!(!env.home_root.join(".codex/config.toml").exists());
}

#[test]
fn empty_dir_grant_from_a_named_account_pane_trusts_each_account_file() {
    let env = Env::new();
    env.rimz()
        .args(["accounts", "add", "claude", "work"])
        .assert()
        .success();
    let bin = write_env_dump_shim(&env, "claude");
    let command = || {
        let mut cmd = env.rimz();
        crate::common::hermetic_providers(&env, &mut cmd)
            .env("PATH", &bin)
            .env(
                "CLAUDE_CONFIG_DIR",
                env.rimz_home().join("accounts/claude/work"),
            );
        cmd
    };
    let output = command()
        .args(["trust", "grant", "--empty-dir", "--harness", "claude"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let work_file = env.rimz_home().join("accounts/claude/work/.claude.json");
    let mut trusted: Vec<_> = stderr
        .lines()
        .filter_map(|line| line.split_once("trusted → ").map(|(_, path)| path))
        .collect();
    trusted.sort_unstable();
    trusted.dedup();
    assert_eq!(trusted.len(), 2, "{stderr}");
    assert!(trusted.contains(&work_file.to_str().unwrap()), "{stderr}");
    let output = command().args(["trust", "--json"]).output().unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = report["empty_dir"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["state"] == "decided"), "{report}");
}

#[test]
fn empty_dir_grant_skips_exact_key_provider_and_never_writes_empty_root() {
    let env = Env::new();
    let bin = write_env_dump_shim(&env, "grok");
    write_env_dump_shim(&env, "claude");
    let grok_home = env.home_root.join(".grok");
    let grok_trust = grok_home.join("trusted_folders.toml");
    let command = || {
        let mut cmd = env.rimz();
        crate::common::hermetic_providers(&env, &mut cmd).env("PATH", &bin);
        cmd
    };

    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let grok_row = report["empty_dir"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "grok")
        .expect("grok empty_dir row");
    assert_eq!(grok_row["state"], "undecided");
    assert_eq!(
        grok_row["key"],
        env.rimz_home().join("empty").to_str().unwrap()
    );
    let fix = grok_row["fix"].as_str().unwrap();
    assert!(
        fix.contains("trusts each folder separately")
            && !fix.contains("rimz trust grant --empty-dir"),
        "{fix}"
    );

    // Bare `trust grant --empty-dir` grants Claude and skips Grok without writing Grok's file.
    let output = command()
        .current_dir(&env.home_root)
        .args(["trust", "grant", "--empty-dir"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("grok (default): skipped")
            && stderr.contains("trusts each folder separately"),
        "{stderr}"
    );
    assert!(
        !stdout.contains("rimz trust grant --empty-dir"),
        "human empty-dir output must not suggest --empty-dir for grok: {stdout}"
    );
    assert!(!grok_trust.exists(), "must never write Grok's empty root");

    // Explicit `--harness grok` names a kind the command cannot grant: it fails without writing.
    let output = command()
        .current_dir(&env.home_root)
        .args(["trust", "grant", "--empty-dir", "--harness", "grok"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("grok (default): skipped")
            && stderr.contains("one or more agent folder-trust grants failed"),
        "{stderr}"
    );
    assert!(!grok_trust.exists());

    // Disabling Grok folder trust makes the empty-dir row read `decided`.
    std::fs::create_dir_all(&grok_home).unwrap();
    std::fs::write(
        grok_home.join("config.toml"),
        "[folder_trust]\nenabled = false\n",
    )
    .unwrap();
    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let grok_row = report["empty_dir"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "grok")
        .unwrap();
    assert_eq!(grok_row["state"], "decided");
}

#[cfg(unix)]
fn link_git_into(bin: &std::path::Path) {
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH");
    let link = bin.join("git");
    if !link.exists() {
        std::os::unix::fs::symlink(git, link).expect("symlink git");
    }
}

#[cfg(unix)]
#[test]
fn empty_dir_grant_skips_wider_keys_in_git_tracked_home() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&env.home_root)
            .status()
            .unwrap()
            .success()
    );
    let bin = write_env_dump_shim(&env, "codex");
    write_env_dump_shim(&env, "grok");
    write_env_dump_shim(&env, "claude");
    write_env_dump_shim(&env, "qodercli");
    link_git_into(&bin);
    let home = env.home_root.canonicalize().unwrap();
    let home_str = home.display().to_string();
    let empty_root = env.rimz_home().join("empty");
    let codex_config = env.home_root.join(".codex/config.toml");
    let grok_trust = env.home_root.join(".grok/trusted_folders.toml");
    let claude_config = env.home_root.join(".claude.json");
    let qoder_settings = env.home_root.join(".qoder/settings.json");

    let command = || {
        let mut cmd = env.rimz();
        crate::common::hermetic_providers(&env, &mut cmd)
            .env_remove("GROK_HOME")
            .env_remove("GROK_FOLDER_TRUST")
            .env_remove("QODER_CONFIG_DIR")
            .env_remove("RIMZ_ANTIGRAVITY_SETTINGS")
            .env_remove("RIMZ_CLAUDE_GLOBAL_CONFIG")
            .env_remove("RIMZ_CODEX_CONFIG")
            .env("PATH", &bin);
        cmd
    };

    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = |kind: &str| {
        report["empty_dir"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == kind)
            .unwrap_or_else(|| panic!("missing empty_dir row for {kind}: {report}"))
            .clone()
    };

    let qoder_row = row("qoder");
    assert_eq!(qoder_row["state"], "undecided");
    assert_eq!(qoder_row["key"], empty_root.to_str().unwrap());
    assert_eq!(qoder_row["fix"], "run `rimz trust grant --empty-dir`");

    let codex_row = row("codex");
    assert_eq!(codex_row["state"], "undecided");
    assert_eq!(codex_row["key"], home_str);
    let codex_fix = codex_row["fix"].as_str().unwrap();
    assert!(
        codex_fix.contains("rimz trust grant --harness codex")
            && codex_fix.contains(&home_str)
            && !codex_fix.contains("rimz trust grant --empty-dir"),
        "{codex_fix}"
    );

    let grok_row = row("grok");
    assert_eq!(grok_row["state"], "undecided");
    assert_eq!(grok_row["key"], home_str);
    let expected_grok_home_fix = format!(
        "answer grok's folder-trust prompt once in a subfolder of `{home_str}`, or disable grok's folder trust for this account (a grant run in `{home_str}` itself does nothing because grok always trusts it)"
    );
    assert_eq!(grok_row["fix"], expected_grok_home_fix);

    let claude_row = row("claude");
    assert_eq!(claude_row["state"], "undecided");
    assert_eq!(claude_row["key"], home_str);
    assert!(
        !claude_row["fix"]
            .as_str()
            .unwrap()
            .contains("rimz trust grant --empty-dir")
    );

    for harness in ["codex", "grok", "claude", "codex,qoder"] {
        let output = command()
            .current_dir(&env.home_root)
            .args(["trust", "grant", "--empty-dir", "--harness", harness])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "--harness {harness} must refuse wider key: {stderr}"
        );
        assert!(
            stderr.contains("would also trust") && stderr.contains(&home_str),
            "--harness {harness}: {stderr}"
        );
        assert!(
            !codex_config.exists()
                && !grok_trust.exists()
                && !claude_config.exists()
                && !qoder_settings.exists(),
            "--harness {harness} must write nothing"
        );
    }

    let output = command()
        .current_dir(&env.home_root)
        .args(["trust", "grant", "--empty-dir"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "bare --empty-dir must succeed when qoder exact-empty-root row is granted: {stderr}"
    );
    assert!(
        stderr.contains("codex (default): skipped")
            && stderr.contains("grok (default): skipped")
            && stderr.contains("claude (default): skipped")
            && stderr.contains(&home_str),
        "{stderr}"
    );
    assert!(qoder_settings.exists());
    assert!(!codex_config.exists() && !grok_trust.exists() && !claude_config.exists());

    let output = command()
        .current_dir(&env.home_root)
        .args(["trust", "grant", "--empty-dir"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "bare --empty-dir must fail when every remaining candidate is wider: {stderr}"
    );
    assert!(!codex_config.exists() && !grok_trust.exists() && !claude_config.exists());

    let output = command()
        .current_dir(&env.home_root)
        .args(["trust", "grant", "--harness", "codex"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "codex next step must work in home repo: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success());
    let after: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let after_state = |kind: &str| {
        after["empty_dir"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == kind)
            .unwrap()["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(after_state("qoder"), "decided");
    assert_eq!(after_state("codex"), "decided");
    assert_eq!(after_state("grok"), "undecided");

    for (name, kind) in [("codex-empty", "codex"), ("grok-empty", "grok")] {
        crate::common::write_definition(
            &env,
            "subagents",
            name,
            &format!("description: Research\nharness: {kind}\ntools: [Read]\nempty-dir: true"),
            "Research.",
        );
    }
    let output = command().args(["doctor", "--json"]).output().unwrap();
    assert!(output.status.success());
    let doctor: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let doctor_grok = doctor["empty_dir"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "grok")
        .expect("doctor grok row");
    assert_eq!(doctor_grok["fix"], expected_grok_home_fix);

    assert!(
        std::process::Command::new("git")
            .args([
                "-C",
                &home_str,
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-q",
                "-m",
                "init",
            ])
            .status()
            .unwrap()
            .success()
    );
    let wt_parent = tempfile::tempdir().unwrap();
    let wt_dir = wt_parent.path().join("home-wt");
    assert!(
        std::process::Command::new("git")
            .args([
                "-C",
                &home_str,
                "worktree",
                "add",
                "-q",
                "-b",
                "wt",
                wt_dir.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    let wt_canonical = wt_dir.canonicalize().unwrap();
    let wt_str = wt_canonical.display().to_string();

    let output = command()
        .current_dir(&wt_canonical)
        .args(["trust", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let wt_report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let wt_grok = wt_report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "grok")
        .expect("linked worktree agents grok row");
    assert_eq!(wt_grok["state"], "undecided");
    assert_eq!(wt_grok["key"], home_str);
    assert_eq!(
        wt_grok["fix"],
        format!(
            "run `rimz trust grant --harness grok` in `{wt_str}`, or answer grok's folder-trust prompt once there"
        )
    );

    let bare_grant = command()
        .current_dir(&wt_canonical)
        .args(["trust", "grant"])
        .output()
        .unwrap();
    let bare_stderr = String::from_utf8_lossy(&bare_grant.stderr);
    let bare_stdout = String::from_utf8_lossy(&bare_grant.stdout);
    assert!(bare_grant.status.success(), "{bare_stderr}");
    assert!(
        bare_stderr.contains("trust: grok undecided; run `rimz trust grant --harness` to write it"),
        "{bare_stderr}"
    );
    assert!(
        bare_stdout.contains(&format!("rimz trust grant --harness grok` in `{wt_str}`"))
            && !bare_stdout.contains("no RimZ command can grant"),
        "{bare_stdout}"
    );

    let wt_grant = command()
        .current_dir(&wt_canonical)
        .args(["trust", "grant", "--harness", "grok"])
        .output()
        .unwrap();
    assert!(
        wt_grant.status.success(),
        "grok grant in linked worktree must succeed: {}",
        String::from_utf8_lossy(&wt_grant.stderr)
    );
    assert!(grok_trust.exists());
    let output = command()
        .current_dir(&wt_canonical)
        .args(["trust", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let after_wt: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let find_grok = |section: &str| {
        after_wt[section]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == "grok")
            .unwrap()["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(find_grok("agents"), "decided");
    assert_eq!(find_grok("empty_dir"), "decided");
}

#[cfg(unix)]
#[test]
fn empty_dir_grant_skips_wider_keys_in_parent_repo() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&env.home_root)
            .status()
            .unwrap()
            .success()
    );
    let parent = env.home_root.canonicalize().unwrap();
    let parent_str = parent.display().to_string();
    let child_home = parent.join("user-home");
    let child_rimz_home = child_home.join(".rimz");
    std::fs::create_dir_all(&child_home).unwrap();
    let bin = write_env_dump_shim(&env, "claude");
    write_env_dump_shim(&env, "codex");
    write_env_dump_shim(&env, "grok");
    write_env_dump_shim(&env, "qodercli");
    link_git_into(&bin);

    let claude_config = child_home.join(".claude.json");
    let codex_config = child_home.join(".codex/config.toml");
    let grok_trust = child_home.join(".grok/trusted_folders.toml");
    let qoder_settings = child_home.join(".qoder/settings.json");
    let empty_root = child_rimz_home.join("empty");

    let command = || {
        let mut cmd = env.rimz();
        crate::common::hermetic_providers(&env, &mut cmd)
            .env("HOME", &child_home)
            .env("RIMZ_HOME", &child_rimz_home)
            .env_remove("GROK_HOME")
            .env_remove("GROK_FOLDER_TRUST")
            .env_remove("QODER_CONFIG_DIR")
            .env_remove("RIMZ_ANTIGRAVITY_SETTINGS")
            .env_remove("RIMZ_CLAUDE_GLOBAL_CONFIG")
            .env_remove("RIMZ_CODEX_CONFIG")
            .env("PATH", &bin);
        cmd
    };

    let add_work = command()
        .current_dir(&child_home)
        .args(["accounts", "add", "claude", "work"])
        .output()
        .unwrap();
    assert!(
        add_work.status.success(),
        "adding claude work account: {}",
        String::from_utf8_lossy(&add_work.stderr)
    );

    let output = command()
        .current_dir(&child_home)
        .args(["trust", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let row_for = |doc: &serde_json::Value, kind: &str, login: &str| {
        doc["empty_dir"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == kind && row["login"] == login)
            .unwrap_or_else(|| panic!("missing empty_dir row for {kind} ({login}): {doc}"))
            .clone()
    };

    let qoder_row = row_for(&report, "qoder", "default");
    assert_eq!(qoder_row["state"], "undecided");
    assert_eq!(qoder_row["key"], empty_root.to_str().unwrap());
    assert_eq!(qoder_row["fix"], "run `rimz trust grant --empty-dir`");

    for kind in ["claude", "codex", "grok"] {
        let entry = row_for(&report, kind, "default");
        assert_eq!(entry["state"], "undecided", "{kind}: {entry}");
        assert_eq!(entry["key"], parent_str, "{kind}: {entry}");
        assert_eq!(
            entry["fix"],
            format!(
                "run `rimz trust grant --harness {kind}` in `{parent_str}`, or answer {kind}'s folder-trust prompt once there"
            ),
            "{kind}: {entry}"
        );
    }

    let claude_work = row_for(&report, "claude", "work");
    assert_eq!(claude_work["state"], "undecided");
    assert_eq!(claude_work["key"], parent_str);
    assert_eq!(
        claude_work["fix"],
        format!(
            "answer claude's folder-trust prompt once in `{parent_str}` on account `work`: run `rimz agents claude --account work` there"
        )
    );

    for harness in ["claude", "codex", "grok", "claude,qoder"] {
        let output = command()
            .current_dir(&child_home)
            .args(["trust", "grant", "--empty-dir", "--harness", harness])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "--harness {harness} must refuse parent-repo wider key: {stderr}"
        );
        assert!(
            stderr.contains("would also trust") && stderr.contains(&parent_str),
            "--harness {harness}: {stderr}"
        );
        assert!(
            !claude_config.exists()
                && !codex_config.exists()
                && !grok_trust.exists()
                && !qoder_settings.exists(),
            "--harness {harness} must write nothing"
        );
    }

    let output = command()
        .current_dir(&child_home)
        .args(["trust", "grant", "--empty-dir"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "bare --empty-dir must grant qoder and skip wider parent-repo rows: {stderr}"
    );
    assert!(
        stderr.contains("claude (default): skipped")
            && stderr.contains("codex (default): skipped")
            && stderr.contains("grok (default): skipped")
            && stderr.contains(&parent_str),
        "{stderr}"
    );
    assert!(qoder_settings.exists());
    assert!(!claude_config.exists() && !codex_config.exists() && !grok_trust.exists());

    let output = command()
        .current_dir(&child_home)
        .args(["trust", "grant", "--empty-dir"])
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "bare --empty-dir must fail when only wider parent-repo rows remain"
    );
    assert!(!claude_config.exists() && !codex_config.exists() && !grok_trust.exists());

    let use_work = command()
        .current_dir(&child_home)
        .args(["accounts", "use", "--global", "claude", "work"])
        .output()
        .unwrap();
    assert!(
        use_work.status.success(),
        "{}",
        String::from_utf8_lossy(&use_work.stderr)
    );
    let output = command()
        .current_dir(&child_home)
        .args(["trust", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let work_selected: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        row_for(&work_selected, "claude", "work")["fix"],
        format!(
            "run `rimz trust grant --harness claude` in `{parent_str}`, or answer claude's folder-trust prompt once there"
        )
    );
    assert_eq!(
        row_for(&work_selected, "claude", "default")["fix"],
        format!(
            "answer claude's folder-trust prompt once in `{parent_str}` on account `default`: run `rimz agents claude --account default` there"
        )
    );

    let grant_work = command()
        .current_dir(&parent)
        .args(["trust", "grant", "--harness", "claude"])
        .output()
        .unwrap();
    assert!(
        grant_work.status.success(),
        "parent-repo claude grant for globally selected work account must succeed: {}",
        String::from_utf8_lossy(&grant_work.stderr)
    );
    let output = command()
        .current_dir(&child_home)
        .args(["trust", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let after_work_grant: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        row_for(&after_work_grant, "claude", "work")["state"],
        "decided"
    );
    assert_eq!(
        row_for(&after_work_grant, "claude", "default")["state"],
        "undecided"
    );

    let use_default = command()
        .current_dir(&child_home)
        .args(["accounts", "use", "--global", "claude", "default"])
        .output()
        .unwrap();
    assert!(
        use_default.status.success(),
        "{}",
        String::from_utf8_lossy(&use_default.stderr)
    );

    let output = command()
        .current_dir(&parent)
        .args(["trust", "grant", "--harness", "claude,codex,grok"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "parent-repo next step must work for claude, codex, and grok: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = command()
        .current_dir(&child_home)
        .args(["trust", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let after: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for (kind, login) in [
        ("claude", "default"),
        ("claude", "work"),
        ("codex", "default"),
        ("grok", "default"),
        ("qoder", "default"),
    ] {
        let entry = row_for(&after, kind, login);
        assert_eq!(entry["state"], "decided", "{kind} ({login}): {entry}");
    }
}

fn exec_request(kind: &str, action: ExecAction) -> ExecRequest {
    ExecRequest {
        result_file: None,
        isolation_default: None,
        kind: AgentKind::new_unchecked(kind),
        action,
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

fn fresh_exec(env: &Env, kind: &str) -> Vec<String> {
    exec_args(
        env,
        &exec_request(
            kind,
            ExecAction::Launch {
                prompt: None,
                extra_args: Vec::new(),
            },
        ),
    )
}

fn resume_exec(env: &Env, kind: &str, session_id: &str) -> Vec<String> {
    exec_args(
        env,
        &exec_request(
            kind,
            ExecAction::Resume {
                session_id: session_id.to_owned(),
                extra_args: Vec::new(),
            },
        ),
    )
}

#[test]
fn trust_grant_clears_folder_decline_with_or_without_project_config() {
    for configured in [false, true] {
        let env = Env::new();
        if configured {
            env.write_config(&env.project_root, CLAUDE_ENV_CONFIG);
        }
        let dismissal = env
            .rimz_home()
            .join("trust")
            .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str())
            .join("folder-trust-prompt.toml");
        std::fs::create_dir_all(dismissal.parent().unwrap()).unwrap();
        std::fs::write(
            &dismissal,
            "dismissed_kinds = ['codex']\ndismissed_at = '2026-01-01T00:00:00Z'\n",
        )
        .unwrap();
        env.rimz().args(["trust", "status"]).assert().success();
        assert!(dismissal.exists());
        env.rimz().args(["trust", "revoke"]).assert().success();
        assert!(dismissal.exists());
        env.rimz().args(["trust", "grant"]).assert().success();
        assert!(!dismissal.exists());
    }
}

#[test]
fn trust_status_grant_revoke_lifecycle() {
    let env = Env::new();
    env.write_config(&env.project_root, CLAUDE_ENV_CONFIG);

    env.rimz()
        .args(["trust", "status"])
        .assert()
        .success()
        .stdout(contains("trust: 1 new"));

    env.rimz()
        .args(["trust", "grant"])
        .assert()
        .success()
        .stdout(contains("trust: 1 granted"));

    env.rimz()
        .args(["trust", "status"])
        .assert()
        .success()
        .stdout(contains("trust: 1 granted"));

    env.rimz()
        .args(["trust", "revoke"])
        .assert()
        .success()
        .stdout(contains("trust: 1 new"));
}

#[test]
fn trust_marks_item_changed_when_content_drifts() {
    let env = Env::new();
    env.write_config(&env.project_root, CLAUDE_ENV_CONFIG);

    env.rimz().args(["trust", "grant"]).assert().success();

    env.write_config(
        &env.project_root,
        "[[agents]]\nname = \"claude\"\nenv = { RIMZ_TEST = \"2\" }\n",
    );

    env.rimz()
        .args(["trust", "status"])
        .assert()
        .success()
        .stdout(contains("trust: 1 changed"));
}

#[test]
fn trust_ignores_non_command_field_edits() {
    let env = Env::new();
    env.write_config(
        &env.project_root,
        "display_name = \"Query Engine\"\n\n[[agents]]\nname = \"claude\"\nenv = { RIMZ_TEST = \"1\" }\n",
    );

    env.rimz().args(["trust", "grant"]).assert().success();

    // Edit a non-item field — `display_name` and `sidebar` are not trust items.
    env.write_config(
        &env.project_root,
        "display_name = \"Query Engine dev\"\nsidebar = true\n\n[[agents]]\nname = \"claude\"\nenv = { RIMZ_TEST = \"1\" }\n",
    );

    env.rimz()
        .args(["trust", "status"])
        .assert()
        .success()
        .stdout(contains("trust: 1 granted"));
}

#[test]
fn trust_status_json_emits_canonical_fields() {
    let env = Env::new();
    env.write_config(&env.project_root, CLAUDE_ENV_CONFIG);

    let output = env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .expect("run rimz");
    assert!(
        output.status.success(),
        "rimz trust status --json failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("parse json");
    assert!(parsed.get("state").is_none(), "{parsed}");
    assert!(parsed["record_dir"].is_string());
    assert!(parsed["warnings"].is_array());
    assert!(parsed["granted_at"].is_null());
    assert!(parsed.get("current_hash").is_none());
    assert!(parsed.get("granted_hash").is_none());
    assert!(parsed.get("surface_diff").is_none());
    assert!(parsed.get("record_path").is_none());
    let items = parsed["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1, "{parsed}");
    assert_eq!(items[0]["id"], "env:claude");
    assert_eq!(items[0]["kind"], "env");
    assert_eq!(items[0]["name"], "claude");
    assert_eq!(items[0]["state"], "new");
    assert!(
        items[0]["current_digest"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    assert!(items[0]["granted_digest"].is_null());
    assert!(items[0]["granted_at"].is_null());
}

#[cfg(unix)]
#[test]
fn saved_untrusted_folder_is_reported_and_never_granted() {
    let env = Env::new();
    let bin = write_env_dump_shim(&env, "codex");
    let config = env.home_root.join("codex.toml");
    let original = format!(
        "# keep this decision\n[projects.{}]\ntrust_level = \"untrusted\"\n",
        toml::Value::String(env.project_root.display().to_string())
    );
    std::fs::write(&config, &original).unwrap();
    let command = || {
        let mut cmd = env.rimz();
        cmd.env("PATH", &bin).env("RIMZ_CODEX_CONFIG", &config);
        cmd
    };
    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["agents"][0]["state"], "restricted");
    assert_eq!(
        report["agents"][0]["key"],
        env.project_root.display().to_string()
    );
    assert!(
        report["agents"][0]["fix"]
            .as_str()
            .unwrap()
            .contains("Open restricted")
    );
    command()
        .args(["trust", "grant", "--harness", "codex"])
        .assert()
        .failure()
        .stderr(contains("saved untrusted"));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    command()
        .args(["trust", "grant", "--harness"])
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
}

#[cfg(unix)]
#[test]
fn folder_trust_status_grant_and_revoke_scope() {
    let env = Env::new();
    std::fs::create_dir(env.project_root.join(".git")).unwrap();
    std::fs::write(env.project_root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    env.write_config(&env.project_root, CLAUDE_ENV_CONFIG);
    let items_dir = env
        .rimz_home()
        .join("trust")
        .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str())
        .join("items");
    let bin = write_env_dump_shim(&env, "codex");
    let config = env.home_root.join("codex.toml");
    std::fs::write(&config, "# preserved\n").unwrap();
    let command = || {
        let mut cmd = env.rimz();
        cmd.env("PATH", &bin).env("RIMZ_CODEX_CONFIG", &config);
        cmd
    };
    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["items"][0]["state"], "new", "{report}");
    assert_eq!(report["agents"][0]["kind"], "codex");
    assert_eq!(report["agents"][0]["state"], "undecided");
    for retired in [
        &["trust", "grant", "--agents"][..],
        &["trust", "grant", "--agents", "codex"][..],
    ] {
        let output = command().args(retired).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{retired:?}: {stderr}");
        assert!(
            stderr.contains("`--agents` was replaced by `--harness`"),
            "{retired:?}: {stderr}"
        );
        assert!(!stderr.contains("--model"), "{retired:?}: {stderr}");
        assert!(
            !items_dir.exists() || std::fs::read_dir(&items_dir).unwrap().next().is_none(),
            "{retired:?} must not write project trust"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "# preserved\n");
    }
    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["items"][0]["state"], "new", "{report}");
    assert_eq!(report["agents"][0]["state"], "undecided");
    command()
        .args(["trust", "grant"])
        .assert()
        .success()
        .stderr(contains(
            "trust: codex undecided; run `rimz trust grant --harness`",
        ));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "# preserved\n");
    command()
        .args(["trust", "grant", "--harness", "codex"])
        .assert()
        .success();
    let granted = std::fs::read_to_string(&config).unwrap();
    assert!(granted.starts_with("# preserved\n"));
    assert!(granted.contains("trust_level = \"trusted\""));
    let output = command().args(["trust", "--json"]).output().unwrap();
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["agents"][0]["state"], "decided");
    command().args(["trust", "revoke"]).assert().success();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), granted);
    command()
        .args(["trust", "grant", "--harness", "absent,codex"])
        .assert()
        .failure()
        .stderr(contains("unknown or undetected"));
    assert!(
        rimz::trust::status_with_roots(&env.project_root, &env.rimz_home())
            .unwrap()
            .items
            .iter()
            .all(|item| item.state == rimz::trust::ItemState::New)
    );
    command()
        .args([
            "trust",
            "grant",
            "--harness",
            "codex",
            "--harness",
            "codex",
            "--json",
        ])
        .assert()
        .success()
        .stderr(contains("codex already decided"));
    std::fs::write(&config, "# preserved\n").unwrap();
    command()
        .args(["trust", "grant", "--harness"])
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), granted);
    std::fs::write(&config, "[").unwrap();
    command()
        .args(["trust", "grant", "--harness", "codex"])
        .assert()
        .failure()
        .stderr(contains("repair or make readable"));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "[");
}

#[cfg(unix)]
#[test]
fn grok_folder_trust_rows_grant_and_flip_revoked_entry() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    std::fs::create_dir(env.project_root.join(".git")).unwrap();
    std::fs::write(env.project_root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let bin = write_env_dump_shim(&env, "grok");
    let trust_file = env.home_root.join(".grok/trusted_folders.toml");
    let command = || {
        let mut cmd = env.rimz();
        cmd.env("PATH", &bin);
        cmd
    };

    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "grok")
        .expect("grok folder-trust row");
    assert_eq!(row["state"], "undecided");
    assert_eq!(row["path"], trust_file.display().to_string());

    command()
        .args(["trust", "grant", "--harness", "grok"])
        .assert()
        .success();
    assert_eq!(
        std::fs::metadata(&trust_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "grok")
        .expect("grok folder-trust row after grant");
    assert_eq!(row["state"], "decided");

    // Flipping back to `trusted = false` reads as undecided and grants in place.
    let key = env.project_root.canonicalize().unwrap();
    std::fs::write(
        &trust_file,
        format!(
            "# keep comment\n[folders.{}]\ntrusted = false\ndecided_at = 1700000000\n",
            toml::Value::String(key.display().to_string())
        ),
    )
    .unwrap();
    let output = command().args(["trust", "--json"]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "grok")
        .expect("grok folder-trust row after revoke");
    assert_eq!(row["state"], "undecided");
    command()
        .args(["trust", "grant", "--harness", "grok"])
        .assert()
        .success();
    let updated = std::fs::read_to_string(&trust_file).unwrap();
    assert!(updated.contains("# keep comment\n"), "{updated}");
    assert!(updated.contains("trusted = true"), "{updated}");
}

/// agy trusts only an exact `trustedWorkspaces` entry: a grant writes the project root to the
/// account's saved list, and a launch from a folder below it carries that folder as
/// session-only trust while the saved file stays as granted.
#[cfg(unix)]
#[test]
fn antigravity_grant_saves_the_project_root_and_a_subfolder_launch_bridges_it() {
    let env = Env::new();
    env.record(&env.project_root);
    std::fs::create_dir(env.project_root.join(".git")).unwrap();
    std::fs::write(env.project_root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let root = env.project_root.canonicalize().unwrap();
    let sub = root.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let bin = write_env_dump_shim(&env, "agy");
    let settings = env.home_root.join(".gemini/antigravity-cli/settings.json");
    let command = || {
        let mut cmd = env.rimz();
        cmd.env("PATH", path_with_front(&bin));
        cmd
    };
    let state = || {
        let output = command().args(["trust", "--json"]).output().unwrap();
        assert!(output.status.success());
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        report["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["kind"] == "antigravity")
            .map(|row| row["state"].clone())
    };
    assert_eq!(state(), Some("undecided".into()));
    command()
        .args(["trust", "grant", "--harness", "antigravity"])
        .assert()
        .success();
    let granted = std::fs::read_to_string(&settings).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&granted).unwrap();
    assert_eq!(saved, serde_json::json!({"trustedWorkspaces": [root]}));
    assert_eq!(state(), Some("decided".into()));

    let dump = env.home_root.join("agy.env");
    command()
        .current_dir(&sub)
        .env("RIMZ_PROJECT_ROOT", &env.project_root)
        .env(
            "RIMZ_WORKSPACE_ID",
            rimz::WorkspaceId::from_project_root(&env.project_root).as_str(),
        )
        .args(fresh_exec(&env, "antigravity"))
        .env("SHELL", "/definitely/not/a/shell")
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("agy launch below a trusted project");
    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    let argv: Vec<&str> = dumped
        .lines()
        .filter_map(|line| {
            line.strip_prefix("ARGV_")
                .and_then(|rest| rest.split_once('='))
        })
        .map(|(_, value)| value)
        .collect();
    let documents: Vec<serde_json::Value> = argv
        .windows(2)
        .filter(|pair| pair[0] == "--settings")
        .map(|pair| serde_json::from_str(pair[1]).unwrap())
        .collect();
    assert_eq!(documents.len(), 1, "{dumped}");
    assert_eq!(
        documents[0]["trustedWorkspaces"],
        serde_json::json!([root, sub]),
        "{dumped}"
    );
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), granted);
}

/// A worktree already holding a same-repository pull request's head branch is the tree
/// `rimz worktree new --from-pr` names, and an agent-started `-w` launch into it inherits agy
/// trust from its trusted primary checkout, so the launch opens its pane.
#[cfg(unix)]
#[test]
fn antigravity_agent_started_launch_into_the_pr_holder_inherits_trust() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    let (head, _) = crate::common::git::publish_pr_ref(&env, "refs/pull/1/head");
    env.rimz()
        .args(["worktree", "new", "feature", "--base", &head])
        .assert()
        .success();
    crate::common::git::configure_github_origin_rewrite(&env);
    let forge = crate::common::write_gh_pr_head_shim(&env, crate::common::gh_same_repo_head());
    let agy = write_env_dump_shim(&env, "agy");
    let path = format!(
        "{}:{}",
        forge.display(),
        path_with_front(&agy).to_string_lossy()
    );
    let install = env
        .rimz()
        .args(["hooks", "install", "antigravity"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(install.status.success(), "{install:?}");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let settings = env.home_root.join(".gemini/antigravity-cli/settings.json");
    let mut saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    let root = env.project_root.canonicalize().unwrap();
    saved["trustedWorkspaces"] = serde_json::json!([root]);
    std::fs::write(&settings, saved.to_string()).unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    let checkout = env
        .rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(checkout.status.success(), "{checkout:?}");
    assert!(
        !env.home_root.join("project-worktrees/pr-1").exists(),
        "the holder is named, not a second tree cut"
    );
    let marker =
        rimz::worktree::read_marker_for_worktree(&env.home_root.join("project-worktrees/feature"))
            .unwrap()
            .unwrap();
    assert_eq!(marker.from_pr, None, "the stop records no PR on the holder");
    crate::common::wait::register_calling_agent(&env);
    let log = env.home_root.join("mux.log");
    let output = env
        .rimz()
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch-session")
        .args([
            "--mux",
            "zellij",
            "agents",
            "antigravity",
            "-w",
            "feature",
            "--bg",
            "--new-pane",
        ])
        .env("PATH", &path)
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("refused"), "{stderr}");
    let worktree = env.home_root.join("project-worktrees/feature");
    let trust = env
        .rimz()
        .current_dir(&worktree)
        .args(["trust", "--json"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(trust.status.success(), "{trust:?}");
    let report: serde_json::Value = serde_json::from_slice(&trust.stdout).unwrap();
    let state = report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "antigravity")
        .map(|row| row["state"].clone());
    assert_eq!(state, Some("decided".into()), "{report}");
    let trace = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        trace.contains("new-pane"),
        "the launch opens its pane: {trace}"
    );
}

/// Qoder keys trust on the launch directory alone, so a grant on the primary checkout leaves the
/// pull-request worktree `rimz worktree new --from-pr` cuts beside it undecided. An agent-started
/// launch with `-w` into that existing tree is preflighted at the tree, and refuses before any
/// pane. A plain directory at a tree's path is no tree to preflight, so that launch fails at the
/// checkout.
#[cfg(unix)]
#[test]
fn qoder_agent_started_launch_into_an_existing_pr_worktree_refuses_the_untrusted_tree() {
    if crate::common::git::git_missing() {
        return;
    }
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::git::publish_pr_ref(&env, "refs/pull/1/head");
    crate::common::git::configure_github_origin_rewrite(&env);
    let forge = crate::common::write_gh_pr_head_shim(&env, crate::common::gh_same_repo_head());
    let qoder = env.home_root.join("qoder-bin");
    std::fs::create_dir_all(&qoder).unwrap();
    let stub = qoder.join("qodercli");
    std::fs::write(&stub, "#!/bin/sh\necho 'qodercli 1.1.72'\n").unwrap();
    std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        forge.display(),
        path_with_front(&qoder).to_string_lossy()
    );
    let install = env
        .rimz()
        .args(["hooks", "install", "qoder"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(install.status.success(), "{install:?}");
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    let settings = env.agent_config_path("qoder");
    let mut saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    let root = env.project_root.canonicalize().unwrap();
    saved["permissions"] = serde_json::json!({"trustDirectories": [root]});
    std::fs::write(&settings, saved.to_string()).unwrap();
    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();
    let checkout = env
        .rimz()
        .args(["worktree", "new", "--from-pr", "1"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(checkout.status.success(), "{checkout:?}");
    crate::common::wait::register_calling_agent(&env);
    let log = env.home_root.join("mux.log");
    let output = env
        .rimz()
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch-session")
        .args([
            "--mux",
            "zellij",
            "agents",
            "qoder",
            "-w",
            "pr-1",
            "--bg",
            "--new-pane",
        ])
        .env("PATH", &path)
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let worktree = env
        .home_root
        .join("project-worktrees/pr-1")
        .canonicalize()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(
        stderr.lines().find_map(|line| line.strip_prefix("error: ")),
        Some(
            format!(
                "agent-started launch refused: qoder has no trust decision for `{0}`; the pane would stop at its folder-trust prompt with nobody watching; ask the user to run `rimz trust grant --harness qoder` in `{0}`, or answer qoder's folder-trust prompt once there; launch from a directory the account already trusts: on `rimz agents`, `--cwd <DIR>` chooses one and dropping `--cwd` uses your own checkout",
                worktree.display()
            )
            .as_str()
        ),
        "{stderr}"
    );
    let trace = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !trace.contains("new-pane") && !trace.contains("new-tab"),
        "a refused launch opens no pane: {trace}"
    );
    let plain = env.home_root.join("project-worktrees/plain");
    std::fs::create_dir_all(&plain).unwrap();
    let output = env
        .rimz()
        .env("RIMZ_AGENT_KIND", "claude")
        .env("RIMZ_AGENT_ID", "launch-session")
        .args([
            "--mux",
            "zellij",
            "agents",
            "qoder",
            "-w",
            "plain",
            "--bg",
            "--new-pane",
        ])
        .env("PATH", &path)
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(
        stderr.lines().find_map(|line| line.strip_prefix("error: ")),
        Some(
            format!(
                "{0}/../project-worktrees/plain is not a linked worktree of {0}",
                env.project_root.display()
            )
            .as_str()
        ),
        "a plain directory at the tree's path fails at the checkout, not at trust: {stderr}"
    );
}

#[test]
fn folder_trust_without_record_uses_the_trusted_project_account() {
    let env = Env::new();
    for name in ["work", "team"] {
        env.rimz()
            .args(["accounts", "add", "claude", name])
            .assert()
            .success();
    }
    env.rimz()
        .args(["accounts", "use", "--global", "claude", "work"])
        .assert()
        .success();
    env.write_config(&env.project_root, "[accounts]\nclaude = 'team'\n");
    env.rimz().args(["trust", "grant"]).assert().success();
    assert!(!env.store().paths().workspace_record.exists());
    let bin = write_env_dump_shim(&env, "claude");
    let output = crate::common::hermetic_providers(&env, &mut env.rimz())
        .env("PATH", bin)
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let claude = report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "claude")
        .unwrap();
    assert_eq!(claude["login"], "team");
    assert!(
        claude["path"]
            .as_str()
            .unwrap()
            .contains("accounts/claude/team")
    );
}

#[test]
fn trust_status_shows_changed_field_diff() {
    let env = Env::new();
    env.write_config(&env.project_root, CLAUDE_ENV_CONFIG);
    env.rimz().args(["trust", "grant"]).assert().success();
    env.write_config(
        &env.project_root,
        "[[agents]]\nname = \"claude\"\nenv = { RIMZ_TEST = \"2\" }\n",
    );

    env.rimz()
        .args(["trust", "status"])
        .assert()
        .success()
        .stdout(contains("trust: 1 changed"))
        .stdout(contains("env:claude"))
        .stdout(contains("changed"))
        .stdout(contains("~ RIMZ_TEST"))
        .stdout(contains("- 1"))
        .stdout(contains("+ 2"));
}

#[test]
fn trust_loads_project_layout_table_without_failing() {
    let env = Env::new();
    env.write_config(
        &env.project_root,
        "[[layout.initial_panes]]\ncommand = \"$SHELL\"\n",
    );

    env.rimz()
        .args(["trust", "status"])
        .assert()
        .success()
        .stdout(contains("trust: no project items"));
}

#[test]
fn trust_status_loads_retired_toml_profile_rows_with_legacy_inner_keys() {
    let env = Env::new();
    env.write_config(
        &env.project_root,
        "[profiles.x]\nharness = \"claude\"\nappend-system-prompt-file = \"x.md\"\n",
    );
    env.rimz()
        .args(["trust", "status"])
        .assert()
        .success()
        .stdout(contains("trust: no project items"));
}

#[test]
fn trust_no_config_reports_no_config() {
    let env = Env::new();
    env.rimz()
        .args(["trust", "status"])
        .assert()
        .success()
        .stdout(contains("trust: no project items"));
}

/// One agent env var on the codex kind — the fixture for the launch-time
/// env-injection gate.
const CODEX_ENV_CONFIG: &str =
    "[[agents]]\nname = \"codex\"\nenv = { RIMZ_TEST_INJECTED = \"yes\" }\n";

#[cfg(unix)]
#[test]
fn trusted_agent_env_reaches_the_spawned_agent() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, CODEX_ENV_CONFIG);
    env.rimz().args(["trust", "grant"]).assert().success();

    let shim_dir = write_env_dump_shim(&env, "codex");
    let dump = env.home_root.join("codex.env");
    env.rimz()
        .args(fresh_exec(&env, "codex"))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("trusted codex env launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped.lines().any(|line| line == "RIMZ_TEST_INJECTED=yes"),
        "agent process env misses the injected var:\n{dumped}"
    );
}

#[test]
fn untrusted_agent_env_refuses_the_launch() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, CODEX_ENV_CONFIG);

    env.rimz()
        .args(fresh_exec(&env, "codex"))
        .assert()
        .failure()
        .stderr(contains("rimz trust grant"));
}

/// Agent-view policy belongs to Claude Code and remains a normal trusted
/// project launch setting.
#[cfg(unix)]
#[test]
fn trusted_claude_agent_view_env_reaches_the_process() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(
        &env.project_root,
        "[[agents]]\nname = \"claude\"\nenv = { CLAUDE_CODE_DISABLE_AGENT_VIEW = \"0\" }\n",
    );
    env.rimz().args(["trust", "grant"]).assert().success();

    let shim_dir = write_env_dump_shim(&env, "claude");
    let dump = env.home_root.join("claude.env");
    env.rimz()
        .args(fresh_exec(&env, "claude"))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("trusted claude env launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped
            .lines()
            .any(|line| line == "CLAUDE_CODE_DISABLE_AGENT_VIEW=0"),
        "claude launch env misses the trusted project value:\n{dumped}"
    );
}

/// A resumed agent funnels through the same exec wrapper as a fresh launch:
/// the pane runs `rimz agents exec` with a resume request, so trusted project
/// env reaches the resumed process, and the child receives the adapter's own
/// resume argv.
#[cfg(unix)]
#[test]
fn resumed_agent_env_funnels_through_the_exec_wrapper() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(
        &env.project_root,
        "[[agents]]\nname = \"claude\"\nenv = { RIMZ_TEST_INJECTED = \"yes\" }\n",
    );
    env.rimz().args(["trust", "grant"]).assert().success();

    let shim_dir = write_env_dump_shim(&env, "claude");
    let dump = env.home_root.join("claude-resume.env");
    env.rimz()
        .args(resume_exec(&env, "claude", "sess-1"))
        .env("SHELL", "/definitely/not/a/shell")
        .env("PATH", path_with_front(&shim_dir))
        .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
        .assert_success_within_timeout("trusted claude resume launch");

    let dumped = std::fs::read_to_string(&dump).expect("read env dump");
    assert!(
        dumped.lines().any(|line| line == "ARGV_1=--resume")
            && dumped.lines().any(|line| line == "ARGV_2=sess-1")
            && dumped.contains("<system_reminder>"),
        "resumed agent misses the resume argv:\n{dumped}"
    );
    assert!(
        !dumped.contains("--system-prompt-snapshot"),
        "an unknown CLI version must not receive a snapshot switch:\n{dumped}"
    );
    assert!(
        dumped.lines().any(|line| line == "RIMZ_TEST_INJECTED=yes"),
        "resumed agent env misses the trusted project var:\n{dumped}"
    );
}

#[test]
fn untrusted_agent_env_refuses_a_resume_launch() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, CODEX_ENV_CONFIG);

    env.rimz()
        .args(resume_exec(&env, "codex", "sess-1"))
        .assert()
        .failure()
        .stderr(contains("rimz trust grant"));
}

/// `rimz agents` gates agent-cell env at the command entry point: an untrusted
/// configured env refuses the whole command before the worktree is created or
/// the tab opens, instead of leaving a failed agent pane behind.
#[test]
fn untrusted_agent_env_refuses_an_agents_launch_before_side_effects() {
    let env = Env::new();
    env.record(&env.project_root);
    env.write_config(&env.project_root, CODEX_ENV_CONFIG);

    env.rimz()
        .args(["agents", "codex", "--worktree=wt-a"])
        .assert()
        .failure()
        .stderr(contains("rimz trust grant"));

    assert!(
        !env.home_root.join("project-worktrees/wt-a").exists(),
        "final launch validation must precede worktree creation"
    );
    assert!(
        !env.state_path_for(&env.project_root).events_log.exists(),
        "final launch validation must precede identity allocation"
    );
}

#[test]
fn workflow_only_project_trust_cli_text_json_changed_diff_and_agents_home_exclusion() {
    let env = Env::new();
    let wf_dir = env.project_root.join(".rimz/workflows/ship");
    std::fs::create_dir_all(&wf_dir).expect("mkdir workflow");
    let script = wf_dir.join("workflow.js");
    std::fs::write(&script, "export default () => 1;\n").expect("write workflow");

    let output = env.rimz().args(["trust", "status"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("trust: 1 new"), "{stdout}");
    assert!(!stdout.contains("no project items"), "{stdout}");
    assert!(
        stdout.contains("workflows:") && stdout.contains("ship"),
        "{stdout}"
    );

    let output = env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["workflows"], serde_json::json!(["ship"]), "{report}");
    assert_eq!(report["items"][0]["id"], "workflow:ship", "{report}");
    assert_eq!(report["items"][0]["state"], "new", "{report}");
    assert!(
        report["items"][0]["current_digest"]
            .as_str()
            .is_some_and(|hash| hash.starts_with("sha256:")),
        "{report}"
    );

    let grant = env.rimz().args(["trust", "grant"]).output().unwrap();
    let grant_stdout = String::from_utf8_lossy(&grant.stdout);
    assert!(grant.status.success(), "{grant_stdout}");
    assert!(grant_stdout.contains("trust: 1 granted"), "{grant_stdout}");
    assert!(grant_stdout.contains("workflow:ship"), "{grant_stdout}");

    std::fs::write(&script, "export default () => 2;\n").expect("edit workflow");
    let changed = env.rimz().args(["trust", "status"]).output().unwrap();
    let changed_stdout = String::from_utf8_lossy(&changed.stdout);
    assert!(changed.status.success(), "{changed_stdout}");
    assert!(
        changed_stdout.contains("trust: 1 changed"),
        "{changed_stdout}"
    );
    assert!(
        changed_stdout.contains("workflow:ship") && changed_stdout.contains("workflow.js"),
        "{changed_stdout}"
    );
    assert!(
        changed_stdout.contains("- export default () => 1;")
            && changed_stdout.contains("+ export default () => 2;"),
        "{changed_stdout}"
    );

    let revoke = env.rimz().args(["trust", "revoke"]).output().unwrap();
    let revoke_stdout = String::from_utf8_lossy(&revoke.stdout);
    assert!(revoke.status.success(), "{revoke_stdout}");
    assert!(revoke_stdout.contains("trust: 1 new"), "{revoke_stdout}");
    assert!(
        !revoke_stdout.contains("no project items"),
        "{revoke_stdout}"
    );

    // When RIMZ_AGENTS_HOME points at <project_root>/.rimz, its workflows are home workflows,
    // never repo workflows.
    let home_override = env
        .rimz()
        .env("RIMZ_AGENTS_HOME", env.project_root.join(".rimz"))
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(home_override.status.success());
    let home_report: serde_json::Value = serde_json::from_slice(&home_override.stdout).unwrap();
    assert_eq!(home_report["items"], serde_json::json!([]), "{home_report}");
    assert_eq!(
        home_report["workflows"],
        serde_json::json!([]),
        "{home_report}"
    );

    // An untrusted workflow-only project does not block an agent launch.
    #[cfg(unix)]
    {
        env.record(&env.project_root);
        let shim_dir = write_env_dump_shim(&env, "codex");
        let dump = env.home_root.join("codex-workflow-only.env");
        env.rimz()
            .args(fresh_exec(&env, "codex"))
            .env("SHELL", "/definitely/not/a/shell")
            .env("PATH", path_with_front(&shim_dir))
            .env("RIMZ_TEST_AGENT_ENV_DUMP", &dump)
            .assert_success_within_timeout("untrusted workflow-only project allows agent launch");
    }
}

#[test]
fn trust_revoke_stops_project_brokers_ends_editors_and_keeps_machine_servers() {
    use rimz::config::MachineConfig;
    use serde_json::{Value, json};
    use std::io::BufReader;
    use std::time::{Duration, Instant};

    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let root = env.project_root.canonicalize().unwrap();

    // Machine config: `rust` (to be overridden by project) and `mach` (hash-equal machine server).
    let machine_rust: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["rs"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"origin": "machine"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let machine_only: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["txt"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"origin": "machine"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let stale_machine_v1: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["md"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v1"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let mut machine = MachineConfig::default();
    machine.lsp.reserve_percent = 0;
    machine.lsp.reserve_min = "0".into();
    machine
        .lsp
        .servers
        .insert("rust".into(), machine_rust.clone());
    machine
        .lsp
        .servers
        .insert("mach".into(), machine_only.clone());
    machine
        .lsp
        .servers
        .insert("stale_mach".into(), stale_machine_v1.clone());
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    // Project config: `proj`, `legacy`, and overridden `rust`.
    env.write_config(
        &env.project_root,
        &format!(
            "[lsp.servers.proj]\ncommand = [{stub:?}]\nextensions = ['py']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n[lsp.servers.proj.init-options]\norigin = 'project'\n\n[lsp.servers.legacy]\ncommand = [{stub:?}]\nextensions = ['rb']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n[lsp.servers.legacy.init-options]\norigin = 'project'\n\n[lsp.servers.rust]\ncommand = [{stub:?}]\nextensions = ['rs']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n[lsp.servers.rust.init-options]\norigin = 'project'\n"
        ),
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    let effective =
        rimz::config::effective::load_with_roots(&machine, &env.project_root, &env.rimz_home())
            .unwrap();

    let sibling_wt = env.home_root.join("sibling-wt");
    std::fs::create_dir_all(&sibling_wt).unwrap();
    let sibling_wt = sibling_wt.canonicalize().unwrap();
    let spawn = |checkout_root: &std::path::Path,
                 name: &str,
                 cfg: &rimz::config::LspServerConfig| {
        let req = rimz::lsp::admission::ServeRequest {
            root: checkout_root.to_path_buf(),
            project: env.project_root.clone(),
            server: name.into(),
            settings_hash: rimz::lsp::history::settings_hash(cfg),
            config: cfg.clone(),
            policy: machine.lsp.clone(),
            eager: false,
        };
        let (broker, dir) = crate::lsp::spawn_test_broker(&env, &req);
        let holder = env.agent_owner_pid();
        assert_eq!(
            crate::lsp::editor_rpc(
                &dir,
                json!({"op":"lease", "pid":holder, "start_token":rimz::proc::process_start_token(holder).unwrap()})
            )["ok"],
            true
        );
        (
            crate::lsp::BrokerGuard {
                broker,
                directory: dir.clone(),
            },
            dir,
        )
    };
    let (mut proj_broker, proj_dir) = spawn(&root, "proj", &effective.lsp_servers["proj"]);
    let (mut wt_broker, _wt_dir) = spawn(&sibling_wt, "proj", &effective.lsp_servers["proj"]);
    let (mut rust_broker, _rust_dir) = spawn(&root, "rust", &effective.lsp_servers["rust"]);
    let (mut mach_broker, mach_dir) = spawn(&root, "mach", &effective.lsp_servers["mach"]);
    let (mut stale_mach_broker, stale_mach_dir) =
        spawn(&root, "stale_mach", &effective.lsp_servers["stale_mach"]);
    let (mut legacy_broker, legacy_dir) = spawn(&root, "legacy", &effective.lsp_servers["legacy"]);
    // Simulate a legacy `project: None` registry row at the checkout root.
    let mut legacy_entry: Value =
        serde_json::from_slice(&std::fs::read(legacy_dir.join("entry.json")).unwrap()).unwrap();
    legacy_entry["project"] = Value::Null;
    std::fs::write(legacy_dir.join("entry.json"), legacy_entry.to_string()).unwrap();

    // Attach an editor to `proj`.
    let mut editor = env
        .rimz()
        .args(["lsp", "attach", "--server", "proj", "--stdio"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut editor_in = editor.stdin.take().unwrap();
    let mut editor_out = BufReader::new(editor.stdout.take().unwrap());
    rimz::lsp::protocol::write_frame(
        &mut editor_in,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"rootUri": url::Url::from_directory_path(&root).unwrap().to_string()}
        }),
    )
    .unwrap();
    let _ = rimz::lsp::protocol::read_frame(&mut editor_out).unwrap();

    let proj_before = crate::lsp::editor_rpc(&proj_dir, json!({"op": "status"}));
    let mach_before = crate::lsp::editor_rpc(&mach_dir, json!({"op": "status"}));
    let stale_mach_before = crate::lsp::editor_rpc(&stale_mach_dir, json!({"op": "status"}));

    // Edit machine config for `stale_mach` before revoke so it is stale, not untrusted.
    let stale_machine_v2: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["md"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v2"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    machine
        .lsp
        .servers
        .insert("stale_mach".into(), stale_machine_v2);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    // Explicit `rimz trust revoke` stops `proj` (both checkouts), `rust`, `legacy` and leaves
    // both `mach` and stale `stale_mach` running.
    let revoke = env.rimz().args(["trust", "revoke"]).output().unwrap();
    let revoke_stdout = String::from_utf8_lossy(&revoke.stdout);
    let revoke_stderr = String::from_utf8_lossy(&revoke.stderr);
    assert!(
        revoke.status.success(),
        "revoke failed: stdout={revoke_stdout}\nstderr={revoke_stderr}"
    );
    for stopped in ["proj", "rust", "legacy"] {
        assert!(
            revoke_stdout.contains(stopped),
            "revoke must name stopped broker {stopped}: {revoke_stdout}"
        );
    }
    assert!(
        !revoke_stdout.contains("stale_mach"),
        "revoke must not report a stale machine-only broker under stopped lsp: {revoke_stdout}"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    for (name, broker) in [
        ("proj", &mut proj_broker.broker),
        ("proj@sibling-wt", &mut wt_broker.broker),
        ("rust", &mut rust_broker.broker),
        ("legacy", &mut legacy_broker.broker),
    ] {
        while broker.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "{name} broker did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    drop(editor_in);
    let editor_output = editor.wait_with_output().unwrap();
    assert_eq!(editor_output.status.code(), Some(3), "{editor_output:?}");
    let editor_stderr = String::from_utf8_lossy(&editor_output.stderr);
    assert!(
        editor_stderr.contains("stopped: untrusted"),
        "attached editor must end with untrusted: {editor_stderr}"
    );

    // `mach` and stale `stale_mach` stay running untouched.
    assert!(
        mach_broker.broker.try_wait().unwrap().is_none(),
        "hash-equal machine server must keep running"
    );
    assert_eq!(
        crate::lsp::editor_rpc(&mach_dir, json!({"op": "status"}))["broker_pid"],
        mach_before["broker_pid"]
    );
    assert!(
        stale_mach_broker.broker.try_wait().unwrap().is_none(),
        "stale machine-only server must keep running across trust revoke"
    );
    assert_eq!(
        crate::lsp::editor_rpc(&stale_mach_dir, json!({"op": "status"}))["broker_pid"],
        stale_mach_before["broker_pid"]
    );

    // Rows and leases stay on disk with dormant reason `untrusted`.
    let proj_kept: Value =
        serde_json::from_slice(&std::fs::read(proj_dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(
        proj_kept["state"]["dormant"]["reason"], "untrusted",
        "{proj_kept}"
    );
    assert!(
        proj_kept["leases"]
            .as_array()
            .unwrap()
            .contains(&proj_before["leases"][0]),
        "{proj_kept}"
    );
    assert!(
        crate::lsp::lsp_records(&env, "broker_exited")
            .iter()
            .any(|record| record["server"] == "proj" && record["details"]["reason"] == "untrusted"),
        "broker_exited must record untrusted reason"
    );
    assert!(
        !crate::lsp::lsp_records(&env, "reconciled").is_empty(),
        "reconcile must record diagnostic entries"
    );

    // Re-granting trust revives `proj` with its kept leases.
    env.rimz().args(["trust", "grant"]).assert().success();
    let status = env
        .rimz()
        .args(["lsp", "status", "--server", "proj", "--json"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_ne!(status["broker_pid"], proj_before["broker_pid"]);
    assert!(
        status["leases"]
            .as_array()
            .unwrap()
            .contains(&proj_before["leases"][0]),
        "{status}"
    );
}

#[test]
fn trust_revoke_warns_without_failing_when_broker_reconcile_fails() {
    use serde_json::json;

    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let root = env.project_root.canonicalize().unwrap();
    env.write_config(
        &env.project_root,
        &format!(
            "[lsp.servers.proj]\ncommand = [{stub:?}]\nextensions = ['py']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n"
        ),
    );
    env.rimz().args(["trust", "grant"]).assert().success();

    // Plant a live-PID registry row with no listening socket so reconcile cannot reach it.
    let dir = env
        .runtime_root
        .join("rimz/lsp")
        .join(rimz::lsp::registry::key(&root, "proj").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let entry = json!({
        "root": root,
        "project": env.project_root,
        "server": "proj",
        "nonce": "dead-sock",
        "broker_pid": std::process::id(),
        "broker_start_token": rimz::proc::process_start_token(std::process::id()).unwrap(),
        "server_pid": null,
        "server_start_token": null,
        "state": {"dormant": {"since_ms": 0, "reason": null}},
        "started_at_ms": 0,
        "ready_at_ms": null,
        "estimate_bytes": 0,
        "settings_hash": "proj-hash",
        "request_count": 0,
        "last_request_at_ms": null,
        "peak_rss_kb": 0,
        "leases": []
    });
    std::fs::write(dir.join("entry.json"), entry.to_string()).unwrap();

    let revoke = env.rimz().args(["trust", "revoke"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&revoke.stdout);
    let stderr = String::from_utf8_lossy(&revoke.stderr);
    assert!(
        revoke.status.success(),
        "revoke must succeed even when broker reconcile warns: stdout={stdout}\nstderr={stderr}"
    );
    assert!(stdout.contains("trust: 1 new"), "{stdout}");
    assert!(
        stderr.contains("trust: lsp:") && stderr.contains("proj"),
        "revoke must print a warning naming the unreachable broker on stderr: {stderr}"
    );
}

#[test]
fn trust_revoke_json_omits_stale_machine_broker_from_stopped_lsp_servers() {
    use rimz::config::MachineConfig;
    use serde_json::{Value, json};
    use std::time::{Duration, Instant};

    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let root = env.project_root.canonicalize().unwrap();

    let mach_v1: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["txt"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v1"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    let mut machine = MachineConfig::default();
    machine.lsp.reserve_percent = 0;
    machine.lsp.reserve_min = "0".into();
    machine.lsp.servers.insert("mach".into(), mach_v1.clone());
    std::fs::create_dir_all(env.rimz_home()).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    env.write_config(
        &env.project_root,
        &format!(
            "[lsp.servers.proj]\ncommand = [{stub:?}]\nextensions = ['py']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n"
        ),
    );
    env.rimz().args(["trust", "grant"]).assert().success();
    let effective =
        rimz::config::effective::load_with_roots(&machine, &env.project_root, &env.rimz_home())
            .unwrap();

    let spawn = |name: &str, cfg: &rimz::config::LspServerConfig| {
        let req = rimz::lsp::admission::ServeRequest {
            root: root.clone(),
            project: env.project_root.clone(),
            server: name.into(),
            settings_hash: rimz::lsp::history::settings_hash(cfg),
            config: cfg.clone(),
            policy: machine.lsp.clone(),
            eager: false,
        };
        let (broker, dir) = crate::lsp::spawn_test_broker(&env, &req);
        (
            crate::lsp::BrokerGuard {
                broker,
                directory: dir.clone(),
            },
            dir,
        )
    };
    let (mut proj_broker, _proj_dir) = spawn("proj", &effective.lsp_servers["proj"]);
    let (mut mach_broker, mach_dir) = spawn("mach", &mach_v1);
    let mach_before = crate::lsp::editor_rpc(&mach_dir, json!({"op": "status"}));

    // Edit machine config so `mach` is stale before revoking trust.
    let mach_v2: rimz::config::LspServerConfig = serde_json::from_value(json!({
        "command": [stub],
        "extensions": ["txt"],
        "root-markers": ["Cargo.toml"],
        "init-options": {"tag": "v2"},
        "memory-estimate": "1M"
    }))
    .unwrap();
    machine.lsp.servers.insert("mach".into(), mach_v2);
    std::fs::write(
        env.rimz_home().join("config.toml"),
        toml::to_string(&std::collections::BTreeMap::from([("lsp", &machine.lsp)])).unwrap(),
    )
    .unwrap();

    let output = env
        .rimz()
        .args(["trust", "revoke", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    let stopped = body["stopped_lsp_servers"]
        .as_array()
        .expect("stopped_lsp_servers must be present when proj stops");
    assert_eq!(
        stopped.len(),
        1,
        "only untrusted project broker must be reported: {body}"
    );
    assert_eq!(stopped[0]["server"], "proj", "{body}");

    let deadline = Instant::now() + Duration::from_secs(10);
    while proj_broker.broker.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "proj broker did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        mach_broker.broker.try_wait().unwrap().is_none(),
        "stale machine broker must keep running"
    );
    assert_eq!(
        crate::lsp::editor_rpc(&mach_dir, json!({"op": "status"}))["broker_pid"],
        mach_before["broker_pid"]
    );
}

#[test]
fn definitions_only_project_trust_cli_text_json_changed_diff_and_agents_home_exclusion() {
    let env = Env::new();
    let def_file = env.project_root.join(".rimz/agents/coder.md");
    std::fs::create_dir_all(def_file.parent().unwrap()).expect("mkdir agents");
    std::fs::write(&def_file, "---\ndescription: Coder\nharness: claude\n---\n")
        .expect("write coder");

    let output = env.rimz().args(["trust", "status"]).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("trust: 1 new"), "{stdout}");
    assert!(!stdout.contains("no project items"), "{stdout}");
    assert!(
        stdout.contains("definitions:") && stdout.contains("agents/coder.md"),
        "{stdout}"
    );

    let output = env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        report["definitions"],
        serde_json::json!(["agents/coder.md"]),
        "{report}"
    );
    assert_eq!(report["items"][0]["id"], "agent:coder", "{report}");
    assert_eq!(report["items"][0]["state"], "new", "{report}");
    assert!(
        report["items"][0]["current_digest"]
            .as_str()
            .is_some_and(|hash| hash.starts_with("sha256:")),
        "{report}"
    );

    let grant = env.rimz().args(["trust", "grant"]).output().unwrap();
    let grant_stdout = String::from_utf8_lossy(&grant.stdout);
    assert!(grant.status.success(), "{grant_stdout}");
    assert!(grant_stdout.contains("trust: 1 granted"), "{grant_stdout}");
    assert!(grant_stdout.contains("agent:coder"), "{grant_stdout}");

    std::fs::write(
        &def_file,
        "---\ndescription: Edited\nharness: claude\n---\n",
    )
    .expect("edit coder");
    let changed = env.rimz().args(["trust", "status"]).output().unwrap();
    let changed_stdout = String::from_utf8_lossy(&changed.stdout);
    assert!(changed.status.success(), "{changed_stdout}");
    assert!(
        changed_stdout.contains("trust: 1 changed"),
        "{changed_stdout}"
    );
    assert!(
        changed_stdout.contains("agent:coder")
            && changed_stdout.contains("- description: Coder")
            && changed_stdout.contains("+ description: Edited"),
        "{changed_stdout}"
    );

    let revoke = env.rimz().args(["trust", "revoke"]).output().unwrap();
    let revoke_stdout = String::from_utf8_lossy(&revoke.stdout);
    assert!(revoke.status.success(), "{revoke_stdout}");
    assert!(revoke_stdout.contains("trust: 1 new"), "{revoke_stdout}");

    let home_override = env
        .rimz()
        .env("RIMZ_AGENTS_HOME", env.project_root.join(".rimz"))
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(home_override.status.success());
    let home_report: serde_json::Value = serde_json::from_slice(&home_override.stdout).unwrap();
    assert_eq!(home_report["items"], serde_json::json!([]), "{home_report}");
    assert_eq!(
        home_report["definitions"],
        serde_json::json!([]),
        "{home_report}"
    );
}

#[test]
fn agents_explain_strips_internal_repo_prefix_from_grant_subagents() {
    let env = Env::new();
    let helper = env.project_root.join(".rimz/subagents/repo-helper.md");
    let dev = env.project_root.join(".rimz/agents/repo-dev.md");
    std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
    std::fs::create_dir_all(dev.parent().unwrap()).unwrap();
    std::fs::write(
        &helper,
        "---\ndescription: Repository helper subagent\nharness: claude\ncapabilities: [read]\n---\nInspect files.\n",
    )
    .unwrap();
    std::fs::write(
        &dev,
        "---\ndescription: Repository developer agent\nharness: claude\ncapabilities: [read, rimz-subagents]\nsubagents: [repo-helper]\n---\nDevelop.\n",
    )
    .unwrap();

    let grant = env.rimz().args(["trust", "grant"]).output().unwrap();
    assert!(
        grant.status.success(),
        "{}",
        String::from_utf8_lossy(&grant.stderr)
    );

    let human = env
        .rimz()
        .args(["agents", "explain", "repo-dev"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&human.stdout);
    assert!(
        human.status.success(),
        "{}",
        String::from_utf8_lossy(&human.stderr)
    );
    let grant_section = stdout
        .split("\nGrant\n")
        .nth(1)
        .and_then(|rest| rest.split("\nSkills\n").next())
        .expect("Grant section");
    assert!(
        grant_section.contains("repo-helper") && !grant_section.contains("~repo-helper"),
        "Grant section leaked internal prefix:\n{grant_section}"
    );
    assert!(
        stdout.contains("RIMZ_AGENT_PROFILE=~repo-dev"),
        "Environment must keep raw tier key:\n{stdout}"
    );

    let json_out = env
        .rimz()
        .args(["agents", "explain", "repo-dev", "--json"])
        .output()
        .unwrap();
    assert!(
        json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(report["profile"]["name"], "repo-dev", "{report}");
    assert_eq!(report["profile"]["chain"][0], "repo-dev", "{report}");
    assert_eq!(
        report["grant"]["subagents"],
        serde_json::json!(["repo-helper"]),
        "{report}"
    );
    assert_eq!(report["env"]["RIMZ_AGENT_PROFILE"], "~repo-dev", "{report}");
}

#[test]
fn held_repo_team_refuses_with_trust_error_under_rimz_teams() {
    let env = Env::new();
    env.record(&env.project_root);
    crate::common::write_definition(
        &env,
        "agents",
        "home-dev",
        "description: Home dev\nharness: claude\ncapabilities: [read]",
        "Work.",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "forge",
        "description: Home forge\nlayout: dev\nleader: dev\nstages: [Build]\nroles:\n  - role: dev\n    profile: home-dev\n    owns: [Build]",
        "Home forge.",
    );
    crate::common::write_definition(
        &env,
        "teams",
        "home-only",
        "description: Home only\nlayout: dev\nleader: dev\nstages: [Build]\nroles:\n  - role: dev\n    profile: home-dev\n    owns: [Build]",
        "Home only.",
    );

    let repo_crew = env.project_root.join(".rimz/teams/repo-crew.md");
    std::fs::create_dir_all(repo_crew.parent().unwrap()).unwrap();
    std::fs::write(
        &repo_crew,
        "---\ndescription: Repo crew\nlayout: dev\nleader: dev\nstages: [Build]\nroles:\n  - role: dev\n    profile: home-dev\n    owns: [Build]\n---\nRepo crew.\n",
    )
    .unwrap();
    let repo_forge = env.project_root.join(".rimz/teams/forge.md");
    std::fs::write(
        &repo_forge,
        "---\ndescription: Repo forge\nlayout: dev\nleader: dev\nstages: [Build]\nroles:\n  - role: dev\n    profile: home-dev\n    owns: [Build]\n---\nRepo forge.\n",
    )
    .unwrap();

    for args in [
        &["teams", "launch", "repo-crew"][..],
        &["teams", "show", "repo-crew"][..],
        &["teams", "repo-crew"][..],
    ] {
        let output = env.rimz().args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "args={args:?} stderr={stderr}"
        );
        assert!(
            stderr.contains("held (new)") && stderr.contains("rimz trust grant team:repo-crew"),
            "args={args:?} stderr={stderr}"
        );
        assert!(
            !stderr.contains("unknown team") && !stderr.contains("neither a teams command"),
            "args={args:?} stderr={stderr}"
        );
    }

    let held_shadow = env
        .rimz()
        .args(["teams", "show", "forge"])
        .output()
        .unwrap();
    let held_shadow_stderr = String::from_utf8_lossy(&held_shadow.stderr);
    assert_eq!(
        held_shadow.status.code(),
        Some(1),
        "held repo namesake must refuse instead of stepping aside: {held_shadow_stderr}"
    );
    assert!(
        held_shadow_stderr.contains("held (new)")
            && held_shadow_stderr.contains("rimz trust grant team:forge"),
        "{held_shadow_stderr}"
    );

    let home_show = env
        .rimz()
        .args(["teams", "show", "home-only"])
        .output()
        .unwrap();
    let home_stdout = String::from_utf8_lossy(&home_show.stdout);
    assert!(
        home_show.status.success(),
        "unaffected home team must keep working: {}",
        String::from_utf8_lossy(&home_show.stderr)
    );
    assert!(home_stdout.contains("home-only.md"), "{home_stdout}");
    assert!(
        !home_stdout.contains(&env.project_root.display().to_string()),
        "{home_stdout}"
    );

    let grant = env.rimz().args(["trust", "grant"]).output().unwrap();
    assert!(
        grant.status.success(),
        "{}",
        String::from_utf8_lossy(&grant.stderr)
    );

    std::fs::write(
        &repo_crew,
        "---\ndescription: Repo crew edited\nlayout: dev\nleader: dev\nstages: [Build]\nroles:\n  - role: dev\n    profile: home-dev\n    owns: [Build]\n---\nRepo crew edited.\n",
    )
    .unwrap();

    for args in [
        &["teams", "launch", "repo-crew"][..],
        &["teams", "show", "repo-crew"][..],
        &["teams", "repo-crew"][..],
    ] {
        let output = env.rimz().args(args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "changed args={args:?} stderr={stderr}"
        );
        assert!(
            stderr.contains("held (changed)") && stderr.contains("rimz trust grant team:repo-crew"),
            "changed args={args:?} stderr={stderr}"
        );
    }

    let granted_sibling = env
        .rimz()
        .args(["teams", "show", "forge"])
        .output()
        .unwrap();
    assert!(
        granted_sibling.status.success(),
        "editing repo-crew must not disturb granted sibling forge: {}",
        String::from_utf8_lossy(&granted_sibling.stderr)
    );
}

#[test]
fn trust_status_and_grant_warn_on_ignored_keys_refused_tasks_and_unreadable_files() {
    use serde_json::Value;

    let clean_env = Env::new();
    std::fs::create_dir_all(clean_env.project_root.join(".rimz")).unwrap();
    std::fs::write(
        clean_env.project_root.join(".rimz/config.toml"),
        "[tasks.healthy]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
    )
    .unwrap();
    let clean_status_raw = clean_env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap()
        .stdout;
    let clean_status_json: Value = serde_json::from_slice(&clean_status_raw).unwrap();
    let clean_keys: std::collections::BTreeSet<_> = clean_status_json
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    std::fs::write(
        clean_env.project_root.join(".rimz/config.toml"),
        "[[hooks]]\nevent = 'stop'\ncommand = 'true'\n\n[tasks.healthy]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
    )
    .unwrap();
    let with_ignored_status = clean_env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(with_ignored_status.status.success());
    let with_ignored_json: Value = serde_json::from_slice(&with_ignored_status.stdout).unwrap();
    assert_eq!(with_ignored_json["items"], clean_status_json["items"]);
    assert!(
        with_ignored_json["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry.as_str().is_some_and(|text| text.contains("hooks"))),
        "{with_ignored_json}"
    );
    assert!(
        String::from_utf8_lossy(&with_ignored_status.stderr).contains("hooks"),
        "{}",
        String::from_utf8_lossy(&with_ignored_status.stderr)
    );
    let clean_grant_json: Value = serde_json::from_slice(
        &clean_env
            .rimz()
            .args(["trust", "grant", "--json"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let clean_grant_keys: std::collections::BTreeSet<_> = clean_grant_json
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();

    let env = Env::new();
    let config = env.project_root.join(".rimz/config.toml");
    let ship_dir = env.project_root.join(".rimz/workflows/ship");
    std::fs::create_dir_all(&ship_dir).unwrap();
    std::fs::write(
        &config,
        concat!(
            "[[hooks]]\n",
            "event = 'stop'\n",
            "command = 'true'\n\n",
            "[tiers]\n",
            "fast = 'haiku'\n\n",
            "[tasks.healthy]\n",
            "cron = '0 * * * *'\n",
            "timeout = '1m'\n",
            "args = ['true']\n",
            "expires = '2099-01-01T00:00:00Z'\n\n",
            "[tasks.one_shot]\n",
            "when = ['pr=open']\n",
            "timeout = '1m'\n",
            "args = ['true']\n\n",
            "[tasks.sync]\n",
            "cron = '0 * * * *'\n",
            "args = ['true']\n",
        ),
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("workflow.js", ship_dir.join("workflow.js")).unwrap();

    let assert_all_warnings = |text: &str, label: &str| {
        assert!(text.contains("hooks"), "{label}: missing hooks:\n{text}");
        assert!(text.contains("tiers"), "{label}: missing tiers:\n{text}");
        assert!(
            text.contains("tasks.healthy.expires"),
            "{label}: missing task-row ignored key:\n{text}"
        );
        assert!(
            text.contains("one_shot") && text.contains("must repeat"),
            "{label}: missing refused task row and reason:\n{text}"
        );
        assert!(
            text.contains("sync") && text.contains("timeout"),
            "{label}: missing action-invalid refused task row and reason:\n{text}"
        );
        #[cfg(unix)]
        assert!(
            text.contains(".rimz/workflows/ship") && text.contains("ship"),
            "{label}: missing unreadable workflow:\n{text}"
        );
    };

    let status = env
        .rimz()
        .args(["--color", "never", "trust", "status"])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_out = String::from_utf8_lossy(&status.stdout);
    assert!(status_out.contains("warnings:"), "{status_out}");
    assert_all_warnings(&status_out, "human status");

    let status_json_out = env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(
        status_json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&status_json_out.stderr)
    );
    let status_json: Value = serde_json::from_slice(&status_json_out.stdout).unwrap();
    let status_keys: std::collections::BTreeSet<_> =
        status_json.as_object().unwrap().keys().cloned().collect();
    assert_eq!(status_keys, clean_keys, "{status_json}");
    let status_warnings_joined = status_json["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert_all_warnings(&status_warnings_joined, "json status warnings array");
    let status_json_err = String::from_utf8_lossy(&status_json_out.stderr);
    assert_all_warnings(&status_json_err, "json status stderr");

    let grant = env
        .rimz()
        .args(["--color", "never", "trust", "grant"])
        .output()
        .unwrap();
    assert!(
        grant.status.success(),
        "{}",
        String::from_utf8_lossy(&grant.stderr)
    );
    let grant_out = String::from_utf8_lossy(&grant.stdout);
    assert!(
        grant_out.contains("task:healthy") && grant_out.contains("granted"),
        "{grant_out}"
    );
    assert!(grant_out.contains("warnings:"), "{grant_out}");
    assert_all_warnings(&grant_out, "human grant");
    let after_grant = rimz::trust::status_with_roots(&env.project_root, &env.rimz_home()).unwrap();
    assert_eq!(
        after_grant
            .items
            .iter()
            .find(|item| item.id == rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "healthy"))
            .map(|item| item.state),
        Some(rimz::trust::ItemState::Granted),
    );
    if cfg!(unix) {
        assert!(
            after_grant
                .items
                .iter()
                .any(|item| item.state == rimz::trust::ItemState::Unreadable),
            "{:?}",
            after_grant.items
        );
    }

    env.rimz().args(["trust", "revoke"]).assert().success();
    let grant_json_out = env
        .rimz()
        .args(["trust", "grant", "--json"])
        .output()
        .unwrap();
    assert!(
        grant_json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&grant_json_out.stderr)
    );
    let grant_json: Value = serde_json::from_slice(&grant_json_out.stdout).unwrap();
    assert_eq!(
        grant_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "task:healthy")
            .unwrap()["state"],
        "granted",
        "{grant_json}"
    );
    let grant_keys: std::collections::BTreeSet<_> =
        grant_json.as_object().unwrap().keys().cloned().collect();
    assert_eq!(grant_keys, clean_grant_keys, "{grant_json}");
    let grant_warnings_joined = grant_json["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert_all_warnings(&grant_warnings_joined, "json grant warnings array");
    let grant_json_err = String::from_utf8_lossy(&grant_json_out.stderr);
    assert_all_warnings(&grant_json_err, "json grant stderr");
}

#[test]
fn trust_grant_and_revoke_accept_single_item_selector_and_reject_invalid_selectors() {
    let env = Env::new();
    env.write_config(
        &env.project_root,
        concat!(
            "[[agents]]\nname = \"claude\"\nenv = { A = \"1\" }\n\n",
            "[tasks.nightly]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
        ),
    );
    let coder = env.project_root.join(".rimz/agents/coder.md");
    std::fs::create_dir_all(coder.parent().unwrap()).unwrap();
    std::fs::write(&coder, "---\ndescription: Coder\nharness: claude\n---\n").unwrap();

    let bad = env
        .rimz()
        .args(["trust", "grant", "bogus:coder"])
        .output()
        .unwrap();
    let bad_stderr = String::from_utf8_lossy(&bad.stderr);
    assert_eq!(bad.status.code(), Some(2), "{bad_stderr}");
    for kind in [
        "agent", "subagent", "team", "trait", "workflow", "task", "lsp", "env", "account",
    ] {
        assert!(bad_stderr.contains(kind), "missing {kind}:\n{bad_stderr}");
    }

    let missing = env
        .rimz()
        .args(["trust", "grant", "agent:missing"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("agent:missing"));

    let granted = env
        .rimz()
        .args(["trust", "grant", "agent:coder", "--json"])
        .output()
        .unwrap();
    assert!(
        granted.status.success(),
        "{}",
        String::from_utf8_lossy(&granted.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&granted.stdout).unwrap();
    let items = report["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .find(|item| item["id"] == "agent:coder")
            .unwrap()["state"],
        "granted"
    );
    assert_eq!(
        items
            .iter()
            .find(|item| item["id"] == "task:nightly")
            .unwrap()["state"],
        "new"
    );
    assert_eq!(
        items
            .iter()
            .find(|item| item["id"] == "env:claude")
            .unwrap()["state"],
        "new"
    );

    env.rimz().args(["trust", "grant"]).assert().success();
    let revoked = env
        .rimz()
        .args(["trust", "revoke", "task:nightly", "--json"])
        .output()
        .unwrap();
    assert!(revoked.status.success());
    let report: serde_json::Value = serde_json::from_slice(&revoked.stdout).unwrap();
    let items = report["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .find(|item| item["id"] == "agent:coder")
            .unwrap()["state"],
        "granted"
    );
    assert_eq!(
        items
            .iter()
            .find(|item| item["id"] == "task:nightly")
            .unwrap()["state"],
        "new"
    );
}

#[test]
fn legacy_trust_toml_grants_nothing_warns_once_and_is_removed() {
    let env = Env::new();
    env.write_config(&env.project_root, CLAUDE_ENV_CONFIG);
    let legacy = env
        .rimz_home()
        .join("trust")
        .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str())
        .join("trust.toml");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, "version = 1\n").unwrap();

    let first = env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(first.status.success());
    let first_json: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(first_json["items"][0]["state"], "new", "{first_json}");
    assert!(
        first_json["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str() == Some(rimz::trust::LEGACY_TRUST_NOTICE)),
        "{first_json}"
    );
    assert!(!legacy.exists());

    let second = env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(second.status.success());
    let second_json: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert!(
        !second_json["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str() == Some(rimz::trust::LEGACY_TRUST_NOTICE)),
        "{second_json}"
    );
}

#[test]
fn launch_refusal_prints_legacy_trust_notice_once_and_removes_file() {
    let env = Env::new();
    env.write_config(&env.project_root, "[accounts]\ncodex = \"default\"\n");
    let legacy = env
        .rimz_home()
        .join("trust")
        .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str())
        .join("trust.toml");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, "version = 1\n").unwrap();

    let first = env
        .rimz()
        .args(["agents", "codex", "hi", "--stay", "false"])
        .output()
        .unwrap();
    assert!(!first.status.success());
    let first_err = String::from_utf8_lossy(&first.stderr);
    assert!(
        first_err.contains("rimz trust grant account:codex"),
        "{first_err}"
    );
    assert!(
        first_err.contains(rimz::trust::LEGACY_TRUST_NOTICE),
        "{first_err}"
    );
    assert!(!legacy.exists());

    let second = env
        .rimz()
        .args(["agents", "codex", "hi", "--stay", "false"])
        .output()
        .unwrap();
    assert!(!second.status.success());
    let second_err = String::from_utf8_lossy(&second.stderr);
    assert!(
        second_err.contains("rimz trust grant account:codex"),
        "{second_err}"
    );
    assert!(
        !second_err.contains(rimz::trust::LEGACY_TRUST_NOTICE),
        "{second_err}"
    );
}

#[test]
fn removed_items_show_as_removed_and_grant_all_cleans_them() {
    let env = Env::new();
    let coder = env.project_root.join(".rimz/agents/coder.md");
    let reviewer = env.project_root.join(".rimz/agents/reviewer.md");
    std::fs::create_dir_all(coder.parent().unwrap()).unwrap();
    std::fs::write(&coder, "---\ndescription: Coder\nharness: claude\n---\n").unwrap();
    std::fs::write(
        &reviewer,
        "---\ndescription: Reviewer\nharness: claude\n---\n",
    )
    .unwrap();

    env.rimz().args(["trust", "grant"]).assert().success();
    std::fs::remove_file(&reviewer).unwrap();

    let status = env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        report["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "agent:reviewer")
            .unwrap()["state"],
        "removed"
    );

    let refuse = env
        .rimz()
        .args(["trust", "grant", "agent:reviewer"])
        .output()
        .unwrap();
    assert_eq!(refuse.status.code(), Some(1));

    let cleaned = env
        .rimz()
        .args(["trust", "grant", "--json"])
        .output()
        .unwrap();
    assert!(cleaned.status.success());
    let report: serde_json::Value = serde_json::from_slice(&cleaned.stdout).unwrap();
    assert!(
        report["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["state"] == "granted"),
        "{report}"
    );
    assert!(
        !report["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "agent:reviewer"),
        "{report}"
    );
}

#[test]
fn unreadable_config_or_workflows_still_reports_status_and_grants_sibling_items() {
    let env = Env::new();
    let coder = env.project_root.join(".rimz/agents/coder.md");
    std::fs::create_dir_all(coder.parent().unwrap()).unwrap();
    std::fs::write(&coder, "---\ndescription: Coder\nharness: claude\n---\n").unwrap();
    std::fs::create_dir_all(env.project_root.join(".rimz/config.toml")).unwrap();
    std::fs::write(env.project_root.join(".rimz/workflows"), "not a dir").unwrap();

    let status = env
        .rimz()
        .args(["trust", "status", "--json"])
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["items"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["items"][0]["id"], "agent:coder");
    assert_eq!(report["items"][0]["state"], "new");
    let warnings = report["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(warnings.contains("config.toml"), "{warnings}");
    assert!(warnings.contains("workflows"), "{warnings}");

    let grant = env
        .rimz()
        .args(["trust", "grant", "agent:coder", "--json"])
        .output()
        .unwrap();
    assert!(
        grant.status.success(),
        "{}",
        String::from_utf8_lossy(&grant.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&grant.stdout).unwrap();
    assert_eq!(report["items"][0]["state"], "granted", "{report}");
}

#[test]
fn home_profile_launches_while_repo_definition_config_and_workflows_are_unreadable() {
    let env = Env::new();
    env.record(&env.project_root);

    let agy = write_env_dump_shim(&env, "agy");
    let path = path_with_front(&agy);
    env.rimz()
        .args(["hooks", "install", "antigravity"])
        .env("PATH", &path)
        .assert()
        .success();

    std::fs::create_dir_all(env.rimz_home().join("agents")).unwrap();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n",
    )
    .unwrap();
    std::fs::write(
        env.rimz_home().join("agents/home_worker.md"),
        "---\ndescription: Home worker\nharness: antigravity\n---\nHome worker.\n",
    )
    .unwrap();

    let settings = env.home_root.join(".gemini/antigravity-cli/settings.json");
    let mut saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    let root = env.project_root.canonicalize().unwrap();
    saved["trustedWorkspaces"] = serde_json::json!([root]);
    std::fs::write(&settings, saved.to_string()).unwrap();

    let workspace = env.resolve_workspace(&env.project_root);
    env.store().record_workspace(&workspace).unwrap();

    std::fs::create_dir_all(env.project_root.join(".rimz/agents")).unwrap();
    std::os::unix::fs::symlink("broken.md", env.project_root.join(".rimz/agents/broken.md"))
        .unwrap();
    std::fs::create_dir_all(env.project_root.join(".rimz/config.toml")).unwrap();
    std::fs::write(env.project_root.join(".rimz/workflows"), "not a dir").unwrap();
    std::fs::write(
        env.project_root.join(".rimz/agents/held_agent.md"),
        "---\ndescription: Held repo agent\nharness: antigravity\n---\nHeld.\n",
    )
    .unwrap();

    let status = env.rimz().args(["trust", "--json"]).output().unwrap();
    assert!(
        status.status.success(),
        "trust --json must succeed while repo files are unreadable: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let trust_json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    let broken_item = trust_json["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|item| item["id"] == "agent:broken")
        .unwrap_or_else(|| panic!("expected agent:broken in trust --json: {trust_json}"));
    assert_eq!(broken_item["state"], "unreadable", "{broken_item}");

    let legacy = env
        .rimz_home()
        .join("trust")
        .join(workspace.workspace_id.as_str())
        .join("trust.toml");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, "version = 1\n").unwrap();

    let log = env.home_root.join("mux.log");
    let output = env
        .rimz()
        .args([
            "--mux",
            "zellij",
            "agents",
            "home_worker",
            "--bg",
            "--new-pane",
        ])
        .env("PATH", &path)
        .env("ZELLIJ_PANE_ID", "1")
        .env("ZELLIJ_SESSION_NAME", &workspace.session_name)
        .env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim())
        .env("RIMZ_TEST_ZELLIJ_LOG", &log)
        .env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{} [Created 1s ago]\n", workspace.session_name),
        )
        .bounded_output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "home profile must launch while repo files are unreadable: {stderr}"
    );
    assert!(
        legacy.exists(),
        "clean home launch must not consume legacy trust.toml"
    );

    let refused = env
        .rimz()
        .args(["agents", "held_agent"])
        .env("PATH", &path)
        .output()
        .unwrap();
    let refused_stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(refused.status.code(), Some(1), "{refused_stderr}");
    assert!(
        refused_stderr.contains("rimz trust grant agent:held_agent"),
        "{refused_stderr}"
    );
    assert!(
        refused_stderr.contains(rimz::trust::LEGACY_TRUST_NOTICE),
        "first held CLI launch must show legacy notice: {refused_stderr}"
    );
    assert!(!legacy.exists(), "legacy notice must be consumed once");

    let refused_again = env
        .rimz()
        .args(["agents", "held_agent"])
        .env("PATH", &path)
        .output()
        .unwrap();
    let again_stderr = String::from_utf8_lossy(&refused_again.stderr);
    assert_eq!(refused_again.status.code(), Some(1), "{again_stderr}");
    assert!(
        !again_stderr.contains(rimz::trust::LEGACY_TRUST_NOTICE),
        "legacy notice must not repeat after consumption: {again_stderr}"
    );
}

#[test]
fn trust_review_shows_privilege_in_human_and_json_without_refusing_or_leaking_env_values() {
    let env = Env::new();
    let home_env_val = "HOME_PRIVATE_VALUE_999";
    let repo_env_val = "REPO_PRIVATE_VALUE_777";

    let home_base = env.agents_home().join("agents/home_base.md");
    std::fs::create_dir_all(home_base.parent().unwrap()).unwrap();
    std::fs::write(
        &home_base,
        format!(
            "---\ndescription: Home base\nharness: claude\nenv:\n  HOME_API_KEY: {home_env_val}\n---\nBase.\n"
        ),
    )
    .unwrap();

    let pack_src = env.home_root.join("pack-src");
    let pack_agent = pack_src.join("crew/agents/auditor.md");
    std::fs::create_dir_all(pack_agent.parent().unwrap()).unwrap();
    std::fs::write(
        pack_src.join("rimz-packs.toml"),
        "[[pack]]\nname = 'crew'\ndescription = 'Crew pack'\npath = 'crew'\n",
    )
    .unwrap();
    std::fs::write(
        &pack_agent,
        "---\ndescription: Pack auditor\nharness: claude\nallowed-tools:\n  - Read\n---\nAudit.\n",
    )
    .unwrap();
    rimz::packs::install(&env.agents_home(), &pack_src).unwrap();

    let coder = env.project_root.join(".rimz/agents/coder.md");
    std::fs::create_dir_all(coder.parent().unwrap()).unwrap();
    std::fs::write(
        &coder,
        "---\ndescription: Repo coder\nextends: home_base\nmode: auto-approve\nallowed-tools:\n  - Bash(cargo test)\n  - Read\n---\nCode.\n",
    )
    .unwrap();

    let broken = env.project_root.join(".rimz/agents/broken.md");
    std::fs::write(
        &broken,
        "---\ndescription: Broken agent\nextends: does_not_exist\n---\nBroken.\n",
    )
    .unwrap();

    #[cfg(unix)]
    {
        let unreadable_wf = env.project_root.join(".rimz/workflows/unreadable");
        std::fs::create_dir_all(&unreadable_wf).unwrap();
        std::os::unix::fs::symlink("workflow.js", unreadable_wf.join("workflow.js")).unwrap();
    }

    let team = env.project_root.join(".rimz/teams/review.md");
    std::fs::create_dir_all(team.parent().unwrap()).unwrap();
    std::fs::write(
        &team,
        "---\nleader: lead\nstages: [Review]\nroles:\n  - role: lead\n    profile: home_base\n    owns: [Review]\n---\nTeam.\n",
    )
    .unwrap();

    env.write_config(
        &env.project_root,
        &format!(
            concat!(
                "[tasks.audit_pack]\n",
                "cron = '0 * * * *'\n",
                "kind = 'agent'\n",
                "target = 'auditor'\n",
                "args = ['--yolo', '-p', 'audit']\n\n",
                "[tasks.review_home]\n",
                "cron = '0 * * * *'\n",
                "kind = 'agent'\n",
                "target = 'home_base'\n",
                "args = ['--auto-approve', '--isolation', 'host']\n\n",
                "[[agents]]\n",
                "name = 'claude'\n",
                "env = {{ REPO_API_KEY = '{repo_env_val}', REPO_MODE = 'strict' }}\n",
            ),
            repo_env_val = repo_env_val
        ),
    );

    for args in [
        &["--color", "never", "trust"][..],
        &["--color", "never", "trust", "grant"][..],
    ] {
        let out = env.rimz().args(args).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "{args:?} must show privilege and never refuse (R6):\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        for hidden in [home_env_val, repo_env_val] {
            assert!(
                !stdout.contains(hidden) && !stderr.contains(hidden),
                "{args:?} leaked env value `{hidden}`:\n{stdout}\n{stderr}"
            );
        }
        assert!(stdout.contains("mode auto-approve"), "{args:?}:\n{stdout}");
        assert!(stdout.contains("Bash(cargo test)"), "{args:?}:\n{stdout}");
        assert!(stdout.contains("HOME_API_KEY"), "{args:?}:\n{stdout}");
        assert!(stdout.contains("REPO_API_KEY"), "{args:?}:\n{stdout}");
        assert!(stdout.contains("mode yolo"), "{args:?}:\n{stdout}");
        assert!(stdout.contains("isolation host"), "{args:?}:\n{stdout}");
        assert!(
            stdout.contains("home profile home_base")
                && stdout.contains("with that profile's powers and env"),
            "{args:?}:\n{stdout}"
        );
        assert!(
            stdout.contains("pack profile crew:auditor")
                && stdout.contains("with that profile's powers and env"),
            "{args:?}:\n{stdout}"
        );
        assert!(stdout.contains("cannot compute"), "{args:?}:\n{stdout}");
    }

    env.rimz().args(["trust", "revoke"]).assert().success();

    for args in [&["trust", "--json"][..], &["trust", "grant", "--json"][..]] {
        let out = env.rimz().args(args).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}:\n{stderr}");
        for hidden in [home_env_val, repo_env_val] {
            assert!(
                !stdout.contains(hidden) && !stderr.contains(hidden),
                "{args:?} leaked env value `{hidden}`"
            );
        }
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let items = report["items"].as_array().unwrap();
        let find = |id: &str| {
            items
                .iter()
                .find(|item| item["id"] == id)
                .unwrap_or_else(|| panic!("missing {id} in {report}"))
        };

        let coder_priv = &find("agent:coder")["privilege"];
        assert_eq!(coder_priv["kind"], "profile", "{coder_priv}");
        assert_eq!(coder_priv["mode"], "auto-approve", "{coder_priv}");
        assert_eq!(
            coder_priv["allowed_tools"],
            serde_json::json!(["Bash(cargo test)", "Read"]),
            "{coder_priv}"
        );
        let coder_env: Vec<&str> = coder_priv["env_keys"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(coder_env.contains(&"HOME_API_KEY"), "{coder_priv}");
        assert_eq!(
            coder_priv["machine_profiles"][0]["origin"], "home",
            "{coder_priv}"
        );
        assert_eq!(
            coder_priv["machine_profiles"][0]["name"], "home_base",
            "{coder_priv}"
        );
        assert_eq!(
            coder_priv["machine_profiles"][0]["relation"], "parent",
            "{coder_priv}"
        );
        assert_eq!(
            coder_priv["machine_profiles"][0]["runs_with_profile_powers_and_env"], true,
            "{coder_priv}"
        );

        let team_priv = &find("team:review")["privilege"];
        assert_eq!(team_priv["kind"], "team", "{team_priv}");
        assert_eq!(team_priv["seats"][0]["role"], "lead", "{team_priv}");
        assert_eq!(
            team_priv["seats"][0]["machine_profiles"][0]["origin"], "home",
            "{team_priv}"
        );
        assert_eq!(
            team_priv["seats"][0]["machine_profiles"][0]["relation"], "team_seat",
            "{team_priv}"
        );

        let pack_task_priv = &find("task:audit_pack")["privilege"];
        assert_eq!(pack_task_priv["kind"], "task", "{pack_task_priv}");
        assert_eq!(
            pack_task_priv["tail_flags"]["mode"], "yolo",
            "{pack_task_priv}"
        );
        assert_eq!(
            pack_task_priv["seats"][0]["mode"], "yolo",
            "{pack_task_priv}"
        );
        assert_eq!(
            pack_task_priv["seats"][0]["machine_profiles"][0]["origin"], "pack",
            "{pack_task_priv}"
        );
        assert_eq!(
            pack_task_priv["seats"][0]["machine_profiles"][0]["pack"], "crew",
            "{pack_task_priv}"
        );
        assert_eq!(
            pack_task_priv["seats"][0]["machine_profiles"][0]["relation"], "task_target",
            "{pack_task_priv}"
        );

        let home_task_priv = &find("task:review_home")["privilege"];
        assert_eq!(
            home_task_priv["tail_flags"]["mode"], "auto-approve",
            "{home_task_priv}"
        );
        assert_eq!(
            home_task_priv["tail_flags"]["isolation"], "host",
            "{home_task_priv}"
        );
        assert_eq!(
            home_task_priv["seats"][0]["mode"], "auto-approve",
            "{home_task_priv}"
        );
        assert_eq!(
            home_task_priv["seats"][0]["isolation"], "host",
            "{home_task_priv}"
        );
        assert_eq!(
            home_task_priv["seats"][0]["machine_profiles"][0]["origin"], "home",
            "{home_task_priv}"
        );

        let env_priv = &find("env:claude")["privilege"];
        assert_eq!(env_priv["kind"], "env", "{env_priv}");
        assert_eq!(env_priv["agent_kind"], "claude", "{env_priv}");
        assert_eq!(
            env_priv["env_keys"],
            serde_json::json!(["REPO_API_KEY", "REPO_MODE"]),
            "{env_priv}"
        );

        assert_eq!(find("agent:broken")["privilege"]["kind"], "uncomputed");
        #[cfg(unix)]
        {
            assert_eq!(find("workflow:unreadable")["state"], "unreadable");
            assert_eq!(
                find("workflow:unreadable")["privilege"]["kind"],
                "uncomputed"
            );
        }
    }
}

#[test]
fn trust_status_heading_summarizes_mixed_item_states() {
    let env = Env::new();
    env.write_config(
        &env.project_root,
        "[tasks.alpha]\nkind = 'agent'\ntarget = 'claude'\n\n\
         [tasks.beta]\nkind = 'agent'\ntarget = 'claude'\n",
    );

    env.rimz()
        .args(["trust", "grant", "task:alpha"])
        .assert()
        .success();

    let mixed_new = env.rimz().args(["trust", "status"]).output().unwrap();
    assert!(mixed_new.status.success(), "{mixed_new:?}");
    let stdout = String::from_utf8_lossy(&mixed_new.stdout);
    assert!(stdout.contains("trust: 1 granted, 1 new"), "{stdout}");
    assert!(!stdout.contains("trust: untrusted"), "{stdout}");

    env.rimz()
        .args(["trust", "grant", "task:beta"])
        .assert()
        .success();
    env.write_config(
        &env.project_root,
        "[tasks.alpha]\nkind = 'agent'\ntarget = 'claude'\n\n\
         [tasks.beta]\nkind = 'agent'\ntarget = 'codex'\n",
    );
    let mixed_changed = env.rimz().args(["trust", "status"]).output().unwrap();
    assert!(mixed_changed.status.success(), "{mixed_changed:?}");
    let stdout = String::from_utf8_lossy(&mixed_changed.stdout);
    assert!(stdout.contains("trust: 1 granted, 1 changed"), "{stdout}");
    assert!(!stdout.contains("trust: stale"), "{stdout}");
}

#[test]
fn trust_grant_clears_folder_trust_dismissal_only_after_success() {
    let env = Env::new();
    env.write_config(
        &env.project_root,
        "[tasks.real]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
    );
    let ws_dir = env
        .rimz_home()
        .join("trust")
        .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str());
    let dismissal = ws_dir.join("folder-trust-prompt.toml");
    std::fs::create_dir_all(&ws_dir).unwrap();
    std::fs::write(&dismissal, "declined = [\"claude\"]\n").unwrap();

    env.rimz()
        .args(["trust", "grant", "task:missing"])
        .assert()
        .failure();
    assert!(
        dismissal.exists(),
        "failed selector grant must not clear folder-trust dismissal"
    );

    let items_blocker = ws_dir.join("items");
    std::fs::write(&items_blocker, "block items dir").unwrap();
    env.rimz().args(["trust", "grant"]).assert().failure();
    assert!(
        dismissal.exists(),
        "failed room-wide grant must not clear folder-trust dismissal"
    );
    std::fs::remove_file(&items_blocker).unwrap();

    env.rimz()
        .args(["trust", "grant", "task:real"])
        .assert()
        .success();
    assert!(
        !dismissal.exists(),
        "successful selector grant clears folder-trust dismissal"
    );

    std::fs::write(&dismissal, "declined = [\"claude\"]\n").unwrap();
    env.rimz().args(["trust", "grant"]).assert().success();
    assert!(
        !dismissal.exists(),
        "successful room-wide grant clears folder-trust dismissal"
    );
}

#[cfg(unix)]
#[test]
fn trust_grant_harness_with_selector_grants_only_named_item_and_rejects_unknown_without_writes() {
    let env = Env::new();
    std::fs::create_dir(env.project_root.join(".git")).unwrap();
    std::fs::write(env.project_root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    env.write_config(
        &env.project_root,
        concat!(
            "[[agents]]\nname = \"claude\"\nenv = { A = \"1\" }\n\n",
            "[tasks.nightly]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
        ),
    );
    let bin = write_env_dump_shim(&env, "codex");
    let config = env.home_root.join("codex.toml");
    std::fs::write(&config, "# preserved\n").unwrap();
    let command = || {
        let mut cmd = env.rimz();
        cmd.env("PATH", &bin).env("RIMZ_CODEX_CONFIG", &config);
        cmd
    };

    for args in [
        &["trust", "grant", "--harness", "absent"][..],
        &["trust", "grant", "--harness", "task:nightly"][..],
        &["trust", "grant", "--harness", "absent,codex"][..],
    ] {
        let out = command().args(args).output().unwrap();
        assert!(
            !out.status.success(),
            "{args:?} must fail on unknown harness:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("unknown or undetected"),
            "{args:?} stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let status = rimz::trust::status_with_roots(&env.project_root, &env.rimz_home()).unwrap();
        assert!(
            status
                .items
                .iter()
                .all(|item| item.state == rimz::trust::ItemState::New),
            "{args:?} must write no project trust record: {:?}",
            status.items
        );
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "# preserved\n",
            "{args:?} must write no provider folder trust"
        );
    }

    let granted = command()
        .args([
            "trust",
            "grant",
            "--harness",
            "codex",
            "task:nightly",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        granted.status.success(),
        "combined --harness codex task:nightly must succeed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&granted.stdout),
        String::from_utf8_lossy(&granted.stderr),
    );
    let report: serde_json::Value = serde_json::from_slice(&granted.stdout).unwrap();
    let items = report["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .find(|item| item["id"] == "task:nightly")
            .unwrap()["state"],
        "granted",
        "{report}"
    );
    assert_eq!(
        items
            .iter()
            .find(|item| item["id"] == "env:claude")
            .unwrap()["state"],
        "new",
        "combined --harness codex task:nightly must grant only task:nightly:\n{report}"
    );
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("trust_level = \"trusted\""),
        "codex folder trust must be written"
    );

    env.rimz()
        .args(["accounts", "add", "claude", "team"])
        .assert()
        .success();
    env.write_config(
        &env.project_root,
        concat!(
            "[accounts]\nclaude = \"team\"\n\n",
            "[[agents]]\nname = \"claude\"\nenv = { A = \"1\" }\n\n",
            "[tasks.nightly]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
        ),
    );
    let claude_bin = write_env_dump_shim(&env, "claude");
    let granted_account = crate::common::hermetic_providers(&env, &mut env.rimz())
        .env("PATH", &claude_bin)
        .args([
            "trust",
            "grant",
            "account:claude",
            "--harness",
            "claude",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        granted_account.status.success(),
        "granting pending account:claude with --harness claude must succeed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&granted_account.stdout),
        String::from_utf8_lossy(&granted_account.stderr),
    );
    let account_report: serde_json::Value =
        serde_json::from_slice(&granted_account.stdout).unwrap();
    let claude_row = account_report["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "claude")
        .unwrap();
    assert_eq!(claude_row["login"], "team", "{account_report}");
    assert_eq!(claude_row["state"], "decided", "{account_report}");
    assert!(
        env.rimz_home()
            .join("accounts/claude/team/.claude.json")
            .exists(),
        "team account folder trust file must be written"
    );
}

#[test]
fn trust_grant_reports_pre_grant_state_diff_and_privilege_for_all_and_selector() {
    let env = Env::new();
    let coder = env.project_root.join(".rimz/agents/coder.md");
    std::fs::create_dir_all(coder.parent().unwrap()).unwrap();
    std::fs::write(
        &coder,
        "---\ndescription: Coder\nharness: claude\nmode: auto-approve\n---\n",
    )
    .unwrap();
    env.write_config(
        &env.project_root,
        concat!(
            "[tasks.nightly]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'old']\n\n",
            "[tasks.old]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['true']\n",
        ),
    );
    env.rimz().args(["trust", "grant"]).assert().success();

    env.write_config(
        &env.project_root,
        concat!(
            "[tasks.nightly]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'new']\n\n",
            "[[agents]]\nname = 'claude'\nenv = { EXTRA_KEY = 'secret_val' }\n",
        ),
    );

    let sel_json_out = env
        .rimz()
        .args(["trust", "grant", "task:nightly", "--json"])
        .output()
        .unwrap();
    assert!(
        sel_json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&sel_json_out.stderr)
    );
    let sel_json: serde_json::Value = serde_json::from_slice(&sel_json_out.stdout).unwrap();
    let sel_granted = sel_json["granted_items"]
        .as_array()
        .expect("grant --json must include granted_items");
    assert_eq!(sel_granted.len(), 1, "{sel_json}");
    assert_eq!(sel_granted[0]["id"], "task:nightly", "{sel_json}");
    assert_eq!(sel_granted[0]["state"], "changed", "{sel_json}");
    assert_eq!(sel_granted[0]["diff"]["kind"], "config", "{sel_json}");
    assert_eq!(sel_granted[0]["privilege"]["kind"], "task", "{sel_json}");
    assert_eq!(
        sel_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "task:nightly")
            .unwrap()["state"],
        "granted",
        "{sel_json}"
    );

    env.write_config(
        &env.project_root,
        concat!(
            "[tasks.nightly]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'v3']\n\n",
            "[[agents]]\nname = 'claude'\nenv = { EXTRA_KEY = 'secret_val' }\n",
        ),
    );
    let sel_human = env
        .rimz()
        .args(["--color", "never", "trust", "grant", "task:nightly"])
        .output()
        .unwrap();
    assert!(
        sel_human.status.success(),
        "{}",
        String::from_utf8_lossy(&sel_human.stderr)
    );
    let sel_stdout = String::from_utf8_lossy(&sel_human.stdout);
    assert!(
        sel_stdout.contains("granted:\n    task:nightly  changed"),
        "selector grant human output must show pre-grant changed state:\n{sel_stdout}"
    );
    assert!(
        sel_stdout.contains("command: echo v3")
            && sel_stdout.contains("- new")
            && sel_stdout.contains("+ v3"),
        "selector grant human output must show privilege and diff:\n{sel_stdout}"
    );

    env.write_config(
        &env.project_root,
        concat!(
            "[tasks.nightly]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'v4']\n\n",
            "[[agents]]\nname = 'claude'\nenv = { EXTRA_KEY = 'secret_val' }\n",
        ),
    );
    let all_json_out = env
        .rimz()
        .args(["trust", "grant", "--json"])
        .output()
        .unwrap();
    assert!(
        all_json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&all_json_out.stderr)
    );
    let all_json: serde_json::Value = serde_json::from_slice(&all_json_out.stdout).unwrap();
    let all_granted = all_json["granted_items"]
        .as_array()
        .expect("grant-all --json must include granted_items");
    let granted_ids: Vec<&str> = all_granted
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(
        granted_ids,
        vec!["task:nightly", "task:old", "env:claude"],
        "grant-all must list new, changed, and removed items without untouched granted items:\n{all_json}"
    );
    assert_eq!(all_granted[0]["state"], "changed", "{all_json}");
    assert_eq!(all_granted[0]["diff"]["kind"], "config", "{all_json}");
    assert_eq!(all_granted[0]["privilege"]["kind"], "task", "{all_json}");
    assert_eq!(all_granted[1]["state"], "removed", "{all_json}");
    assert_eq!(all_granted[2]["state"], "new", "{all_json}");
    assert_eq!(all_granted[2]["privilege"]["kind"], "env", "{all_json}");

    let noop_json_out = env
        .rimz()
        .args(["trust", "grant", "--json"])
        .output()
        .unwrap();
    assert!(noop_json_out.status.success());
    let noop_json: serde_json::Value = serde_json::from_slice(&noop_json_out.stdout).unwrap();
    assert_eq!(
        noop_json["granted_items"],
        serde_json::json!([]),
        "idempotent grant-all must emit empty granted_items array:\n{noop_json}"
    );

    env.write_config(
        &env.project_root,
        "[tasks.nightly]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'v5']\n",
    );
    let all_human = env
        .rimz()
        .args(["--color", "never", "trust", "grant"])
        .output()
        .unwrap();
    assert!(
        all_human.status.success(),
        "{}",
        String::from_utf8_lossy(&all_human.stderr)
    );
    let all_stdout = String::from_utf8_lossy(&all_human.stdout);
    assert!(
        all_stdout.contains("granted:\n")
            && all_stdout.contains("env:claude  removed")
            && all_stdout.contains("task:nightly  changed")
            && all_stdout.contains("- v4")
            && all_stdout.contains("+ v5")
            && all_stdout.contains("command: echo v5"),
        "grant-all human output must show pre-grant removed/changed state, diff, and privilege:\n{all_stdout}"
    );
    assert!(
        !all_stdout.contains("secret_val"),
        "grant output must not leak env values:\n{all_stdout}"
    );

    let agents_dir = env.project_root.join(".rimz/agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("base.md"),
        "---\ndescription: Base\nharness: claude\nmode: yolo\n---\nBase body.\n",
    )
    .unwrap();
    env.rimz()
        .args(["trust", "grant", "agent:base"])
        .assert()
        .success();
    std::fs::write(
        agents_dir.join("child.md"),
        "---\ndescription: Child\nextends: base\n---\nChild body.\n",
    )
    .unwrap();
    let child_json_out = env
        .rimz()
        .args(["trust", "grant", "agent:child", "--json"])
        .output()
        .unwrap();
    assert!(
        child_json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&child_json_out.stderr)
    );
    let child_json: serde_json::Value = serde_json::from_slice(&child_json_out.stdout).unwrap();
    let child_granted = child_json["granted_items"].as_array().unwrap();
    assert_eq!(child_granted.len(), 1, "{child_json}");
    assert_eq!(child_granted[0]["id"], "agent:child", "{child_json}");
    assert_eq!(child_granted[0]["state"], "new", "{child_json}");
    assert_eq!(
        child_granted[0]["privilege"]["kind"], "profile",
        "{child_json}"
    );
    assert_eq!(
        child_granted[0]["privilege"]["mode"], "yolo",
        "{child_json}"
    );
}

#[test]
fn trust_revoke_json_includes_project_and_lsp_reconcile_warnings() {
    use serde_json::json;

    let env = Env::new();
    std::fs::write(env.project_root.join("Cargo.toml"), "").unwrap();
    let stub = crate::common::cargo_bin("lsp-server-stub", env!("CARGO_BIN_EXE_lsp-server-stub"));
    let root = env.project_root.canonicalize().unwrap();
    env.write_config(
        &env.project_root,
        &format!(
            concat!(
                "[[hooks]]\nevent = 'stop'\ncommand = 'true'\n\n",
                "[lsp.servers.proj]\ncommand = [{stub:?}]\nextensions = ['py']\nroot-markers = ['Cargo.toml']\nmemory-estimate = '1M'\n",
            ),
            stub = stub
        ),
    );
    env.rimz().args(["trust", "grant"]).assert().success();

    let dir = env
        .runtime_root
        .join("rimz/lsp")
        .join(rimz::lsp::registry::key(&root, "proj").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let entry = json!({
        "root": root,
        "project": env.project_root,
        "server": "proj",
        "nonce": "dead-sock",
        "broker_pid": std::process::id(),
        "broker_start_token": rimz::proc::process_start_token(std::process::id()).unwrap(),
        "server_pid": null,
        "server_start_token": null,
        "state": {"dormant": {"since_ms": 0, "reason": null}},
        "started_at_ms": 0,
        "ready_at_ms": null,
        "estimate_bytes": 0,
        "settings_hash": "proj-hash",
        "request_count": 0,
        "last_request_at_ms": null,
        "peak_rss_kb": 0,
        "leases": []
    });
    std::fs::write(dir.join("entry.json"), entry.to_string()).unwrap();

    let revoke_json_out = env
        .rimz()
        .args(["trust", "revoke", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&revoke_json_out.stdout);
    let stderr = String::from_utf8_lossy(&revoke_json_out.stderr);
    assert!(
        revoke_json_out.status.success(),
        "revoke --json must succeed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let body: serde_json::Value = serde_json::from_slice(&revoke_json_out.stdout).unwrap();
    let warnings: Vec<&str> = body["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|entry| entry.as_str())
        .collect();
    assert!(
        warnings.iter().any(|w| w.contains("hooks")),
        "revoke --json warnings must include project warnings: {body}"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("trust: lsp:") && w.contains("proj")),
        "revoke --json warnings must include LSP reconcile warnings: {body}"
    );
    assert!(
        stderr.contains("warning: ") && stderr.contains("hooks") && stderr.contains("trust: lsp:"),
        "revoke --json stderr must print warnings:\n{stderr}"
    );
    assert_eq!(
        stderr.matches("trust: lsp:").count(),
        1,
        "revoke --json stderr must not duplicate LSP reconcile warning:\n{stderr}"
    );

    env.rimz().args(["trust", "grant"]).assert().success();
    let revoke_human = env
        .rimz()
        .args(["--color", "never", "trust", "revoke"])
        .output()
        .unwrap();
    assert!(revoke_human.status.success());
    let human_stdout = String::from_utf8_lossy(&revoke_human.stdout);
    let human_stderr = String::from_utf8_lossy(&revoke_human.stderr);
    assert!(
        human_stdout.contains("warnings:")
            && human_stdout.contains("hooks")
            && human_stdout.contains("trust: lsp:")
            && human_stdout.contains("proj"),
        "revoke human output must list project and LSP warnings:\n{human_stdout}"
    );
    assert!(
        human_stderr.contains("trust: lsp:") && human_stderr.contains("proj"),
        "revoke human stderr must keep LSP reconcile warning:\n{human_stderr}"
    );
}

#[test]
fn trust_grant_prints_receipt_and_warns_when_clearing_folder_trust_dismissal_fails() {
    let env = Env::new();
    env.write_config(
        &env.project_root,
        concat!(
            "[tasks.alpha]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'alpha']\n\n",
            "[tasks.beta]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'beta']\n",
        ),
    );
    let dismissal = env
        .rimz_home()
        .join("trust")
        .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str())
        .join("folder-trust-prompt.toml");
    std::fs::create_dir_all(&dismissal).unwrap();
    let dismissal_display = dismissal.display().to_string();

    let sel_text = env
        .rimz()
        .args(["--color", "never", "trust", "grant", "task:alpha"])
        .output()
        .unwrap();
    let sel_text_stdout = String::from_utf8_lossy(&sel_text.stdout);
    let sel_text_stderr = String::from_utf8_lossy(&sel_text.stderr);
    assert!(
        sel_text.status.success(),
        "selector text grant must exit 0 when dismissal clear fails:\nstdout:\n{sel_text_stdout}\nstderr:\n{sel_text_stderr}"
    );
    assert!(
        sel_text_stdout.contains("granted:\n    task:alpha  new")
            && sel_text_stdout.contains("command: echo alpha"),
        "selector text grant must print receipt:\n{sel_text_stdout}"
    );
    assert!(
        sel_text_stderr.contains("warning:") && sel_text_stderr.contains(&dismissal_display),
        "selector text grant must warn on stderr naming dismissal path:\n{sel_text_stderr}"
    );
    assert!(dismissal.is_dir());

    env.write_config(
        &env.project_root,
        concat!(
            "[tasks.alpha]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'alpha-v2']\n\n",
            "[tasks.beta]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'beta']\n",
        ),
    );
    let sel_json_out = env
        .rimz()
        .args(["trust", "grant", "task:alpha", "--json"])
        .output()
        .unwrap();
    let sel_json_stdout = String::from_utf8_lossy(&sel_json_out.stdout);
    let sel_json_stderr = String::from_utf8_lossy(&sel_json_out.stderr);
    assert!(
        sel_json_out.status.success(),
        "selector JSON grant must exit 0 when dismissal clear fails:\nstdout:\n{sel_json_stdout}\nstderr:\n{sel_json_stderr}"
    );
    let sel_json: serde_json::Value = serde_json::from_slice(&sel_json_out.stdout).unwrap();
    let sel_granted = sel_json["granted_items"].as_array().unwrap();
    assert_eq!(sel_granted.len(), 1, "{sel_json}");
    assert_eq!(sel_granted[0]["id"], "task:alpha", "{sel_json}");
    assert_eq!(sel_granted[0]["state"], "changed", "{sel_json}");
    assert_eq!(sel_granted[0]["diff"]["kind"], "config", "{sel_json}");
    assert_eq!(sel_granted[0]["privilege"]["kind"], "task", "{sel_json}");
    assert!(
        sel_json_stderr.contains("warning:") && sel_json_stderr.contains(&dismissal_display),
        "selector JSON grant must warn on stderr naming dismissal path:\n{sel_json_stderr}"
    );

    let all_text = env
        .rimz()
        .args(["--color", "never", "trust", "grant"])
        .output()
        .unwrap();
    let all_text_stdout = String::from_utf8_lossy(&all_text.stdout);
    let all_text_stderr = String::from_utf8_lossy(&all_text.stderr);
    assert!(
        all_text.status.success(),
        "grant-all text must exit 0 when dismissal clear fails:\nstdout:\n{all_text_stdout}\nstderr:\n{all_text_stderr}"
    );
    assert!(
        all_text_stdout.contains("granted:\n    task:beta  new")
            && all_text_stdout.contains("command: echo beta"),
        "grant-all text must print receipt:\n{all_text_stdout}"
    );
    assert!(
        all_text_stderr.contains("warning:") && all_text_stderr.contains(&dismissal_display),
        "grant-all text must warn on stderr naming dismissal path:\n{all_text_stderr}"
    );

    env.write_config(
        &env.project_root,
        concat!(
            "[tasks.alpha]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'alpha-v2']\n\n",
            "[tasks.beta]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'beta-v2']\n",
        ),
    );
    let all_json_out = env
        .rimz()
        .args(["trust", "grant", "--json"])
        .output()
        .unwrap();
    let all_json_stdout = String::from_utf8_lossy(&all_json_out.stdout);
    let all_json_stderr = String::from_utf8_lossy(&all_json_out.stderr);
    assert!(
        all_json_out.status.success(),
        "grant-all JSON must exit 0 when dismissal clear fails:\nstdout:\n{all_json_stdout}\nstderr:\n{all_json_stderr}"
    );
    let all_json: serde_json::Value = serde_json::from_slice(&all_json_out.stdout).unwrap();
    let all_granted = all_json["granted_items"].as_array().unwrap();
    assert_eq!(all_granted.len(), 1, "{all_json}");
    assert_eq!(all_granted[0]["id"], "task:beta", "{all_json}");
    assert_eq!(all_granted[0]["state"], "changed", "{all_json}");
    assert_eq!(all_granted[0]["diff"]["kind"], "config", "{all_json}");
    assert!(
        all_json_stderr.contains("warning:") && all_json_stderr.contains(&dismissal_display),
        "grant-all JSON must warn on stderr naming dismissal path:\n{all_json_stderr}"
    );
}

#[test]
fn trust_grant_clears_folder_trust_dismissal_on_post_grant_error() {
    use std::process::Stdio;

    let broken_pipe = || -> Stdio {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        Stdio::from(writer)
    };

    let env = Env::new();
    env.write_config(
        &env.project_root,
        concat!(
            "unknown_key = true\n\n",
            "[tasks.alpha]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'alpha']\n\n",
            "[tasks.beta]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'beta']\n",
        ),
    );
    let ws_dir = env
        .rimz_home()
        .join("trust")
        .join(rimz::WorkspaceId::from_project_root(&env.project_root).as_str());
    let dismissal = ws_dir.join("folder-trust-prompt.toml");
    std::fs::create_dir_all(&ws_dir).unwrap();

    std::fs::write(&dismissal, "declined = [\"claude\"]\n").unwrap();
    let sel_text = env
        .rimz()
        .args(["--color", "never", "trust", "grant", "task:alpha"])
        .stdout(broken_pipe())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert!(
        !sel_text.status.success(),
        "selector text grant must fail when writing stdout fails"
    );
    assert!(
        rimz::trust::is_item_granted_with_roots(
            &env.project_root,
            &env.rimz_home(),
            &rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "alpha"),
        )
        .unwrap(),
        "task:alpha must already be granted before stdout write failed"
    );
    assert!(
        !dismissal.exists(),
        "selector grant must clear folder-trust dismissal even when post-grant output fails"
    );

    std::fs::write(&dismissal, "declined = [\"claude\"]\n").unwrap();
    let all_json = env
        .rimz()
        .args(["trust", "grant", "--json"])
        .stdout(Stdio::piped())
        .stderr(broken_pipe())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert!(
        !all_json.status.success(),
        "grant-all --json must fail when writing warnings to stderr fails"
    );
    assert!(
        rimz::trust::is_item_granted_with_roots(
            &env.project_root,
            &env.rimz_home(),
            &rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "beta"),
        )
        .unwrap(),
        "task:beta must already be granted before JSON warning write failed"
    );
    assert!(
        !dismissal.exists(),
        "grant-all --json must clear folder-trust dismissal even when post-grant output fails"
    );

    #[cfg(unix)]
    {
        std::fs::create_dir(env.project_root.join(".git")).unwrap();
        std::fs::write(env.project_root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        env.write_config(
            &env.project_root,
            concat!(
                "[tasks.alpha]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'alpha']\n\n",
                "[tasks.beta]\ncron = '0 * * * *'\ntimeout = '1m'\nargs = ['echo', 'beta-v2']\n",
            ),
        );
        let bin = write_env_dump_shim(&env, "codex");
        let config = env.home_root.join("codex.toml");
        std::fs::write(&config, "# preserved\n").unwrap();
        std::fs::write(&dismissal, "declined = [\"codex\"]\n").unwrap();
        let harness_fail = env
            .rimz()
            .env("PATH", &bin)
            .env("RIMZ_CODEX_CONFIG", &config)
            .args(["--color", "never", "trust", "grant", "--harness", "codex"])
            .stdout(Stdio::piped())
            .stderr(broken_pipe())
            .spawn()
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert!(
            !harness_fail.status.success(),
            "--harness grant must fail when folder-trust preview cannot write stderr"
        );
        assert!(
            rimz::trust::is_item_granted_with_roots(
                &env.project_root,
                &env.rimz_home(),
                &rimz::trust::ItemId::new(rimz::trust::ItemKind::Task, "beta"),
            )
            .unwrap(),
            "task:beta v2 must be granted before folder-trust preview fails"
        );
        assert!(
            !dismissal.exists(),
            "grant --harness must clear folder-trust dismissal even when post-grant preview fails"
        );
    }
}
