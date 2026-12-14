use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use serde::Deserialize;

use crate::{files, gates};

pub(crate) mod builder;
pub(crate) mod driver;
pub(crate) mod isolation;
pub(crate) mod recipe;
pub(crate) mod recorder;

use recipe::Recipe;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CaptureArgs {
    pub(crate) adapter: String,
    pub(crate) scenarios: Vec<String>,
    pub(crate) out_dir: PathBuf,
    pub(crate) dry_run: bool,
    pub(crate) allow_real_login: bool,
}

#[derive(Debug, Deserialize)]
struct FinalizeReport {
    entries: Vec<FinalizeEntry>,
}

#[derive(Debug, Deserialize)]
struct FinalizeEntry {
    scenario: String,
    status: String,
    #[serde(default)]
    output_path: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

pub(crate) fn parse_capture_args(cwd: &Path, args: &[String]) -> Result<CaptureArgs> {
    let mut adapter: Option<String> = None;
    let mut scenarios: Vec<String> = Vec::new();
    let mut out_dir: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut allow_real_login = false;

    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        if arg == "--dry-run" {
            dry_run = true;
            idx += 1;
        } else if arg == "--allow-real-login" {
            allow_real_login = true;
            idx += 1;
        } else if let Some(val) = arg.strip_prefix("--scenario=") {
            validate_arg_value("--scenario", val)?;
            if !scenarios.iter().any(|existing| existing == val) {
                scenarios.push(val.to_owned());
            }
            idx += 1;
        } else if arg == "--scenario" {
            idx += 1;
            let val = args
                .get(idx)
                .ok_or_else(|| anyhow::anyhow!("--scenario requires a slug"))?;
            validate_arg_value("--scenario", val)?;
            if !scenarios.iter().any(|existing| existing == val) {
                scenarios.push(val.clone());
            }
            idx += 1;
        } else if let Some(val) = arg.strip_prefix("--out=") {
            validate_arg_value("--out", val)?;
            if out_dir.is_some() {
                bail!("--out may only be specified once");
            }
            out_dir = Some(resolve_path(cwd, val));
            idx += 1;
        } else if arg == "--out" {
            idx += 1;
            let val = args
                .get(idx)
                .ok_or_else(|| anyhow::anyhow!("--out requires a directory path"))?;
            validate_arg_value("--out", val)?;
            if out_dir.is_some() {
                bail!("--out may only be specified once");
            }
            out_dir = Some(resolve_path(cwd, val));
            idx += 1;
        } else if arg.starts_with('-') {
            bail!(
                "unknown capture flag `{arg}`; usage: cargo xtask capture <adapter> [--scenario <slug>]... --out <dir> [--dry-run] [--allow-real-login]"
            );
        } else if adapter.is_none() {
            if !is_valid_adapter(arg) {
                bail!("invalid adapter name `{arg}`");
            }
            adapter = Some(arg.to_owned());
            idx += 1;
        } else {
            bail!(
                "unexpected positional argument `{arg}`; usage: cargo xtask capture <adapter> [--scenario <slug>]... --out <dir> [--dry-run] [--allow-real-login]"
            );
        }
    }

    let adapter = adapter.ok_or_else(|| {
        anyhow::anyhow!(
            "missing <adapter>; usage: cargo xtask capture <adapter> [--scenario <slug>]... --out <dir> [--dry-run] [--allow-real-login]"
        )
    })?;
    let out_dir = out_dir.ok_or_else(|| {
        anyhow::anyhow!(
            "missing required --out <dir>; usage: cargo xtask capture <adapter> [--scenario <slug>]... --out <dir> [--dry-run] [--allow-real-login]"
        )
    })?;

    Ok(CaptureArgs {
        adapter,
        scenarios,
        out_dir,
        dry_run,
        allow_real_login,
    })
}

fn validate_arg_value(flag: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() || value.starts_with('-') {
        bail!("{flag} requires a value, got `{value}`");
    }
    Ok(())
}

fn resolve_path(cwd: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

fn resolve_user_path(cwd: &Path, real_home: &Path, raw: &str) -> PathBuf {
    if raw == "~" {
        real_home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        real_home.join(rest)
    } else {
        resolve_path(cwd, raw)
    }
}

fn is_valid_adapter(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub(crate) fn run_recorder_mode(args: &[String]) -> Result<bool> {
    recorder::run_recorder_mode(args)
}

#[expect(
    clippy::print_stdout,
    reason = "cargo xtask capture prints per-scenario status lines to stdout as its operator contract"
)]
fn emit_status_line(line: &str) {
    println!("{line}");
}

pub(crate) fn run(root: &Path, args: &[String]) -> Result<()> {
    let cwd = std::env::current_dir().context("resolving current working directory")?;
    let parsed = parse_capture_args(&cwd, args)?;
    let recipe = Recipe::load_for_adapter(root, &parsed.adapter)?;

    let selected_slugs: Vec<String> = if parsed.scenarios.is_empty() {
        recipe
            .scenarios
            .iter()
            .map(|s| s.slug.clone())
            .chain(recipe.skip.iter().map(|s| s.slug.clone()))
            .collect()
    } else {
        for slug in &parsed.scenarios {
            if recipe.find_scenario(slug).is_none() && recipe.find_skip(slug).is_none() {
                bail!(
                    "scenario `{slug}` is not declared in recipe `xtask/recipes/{}.toml`",
                    recipe.adapter
                );
            }
        }
        parsed.scenarios.clone()
    };

    let real_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("HOME environment variable is not set"))?;
    let cred_env_name = recipe.credentials.env_var.as_deref();
    let cred_source: Option<PathBuf> = cred_env_name
        .and_then(|var| std::env::var(var).ok())
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
        .map(|val| resolve_user_path(&cwd, &real_home, &val));

    check_live_allowed(&recipe, parsed.dry_run)?;

    let _signal_guard = isolation::SignalCleanupGuard::install()?;
    let provider_bin = resolve_provider_bin(&recipe, &real_home)?;
    let rimz_bin = resolve_rimz_bin(root, &cwd, &real_home)?;
    let version = probe_provider_version(&recipe, &provider_bin, &rimz_bin, &real_home)?;

    if parsed.dry_run {
        let summary = driver::dry_run_probe(&recipe, &provider_bin, &rimz_bin, &real_home)?;
        emit_status_line(&format!(
            "dry-run: adapter={} version={} bin={} hooks_installed={} hooks_observed={} pane_lines={} ready={} isolation=clean",
            recipe.adapter,
            version,
            provider_bin.display(),
            summary.hooks_installed,
            summary.hooks_observed,
            summary.pane_non_empty_lines,
            summary.ready_signal
        ));
        for slug in &selected_slugs {
            if let Some(skip) = recipe.find_skip(slug) {
                emit_status_line(&format!("{slug}: skipped: {}", skip.reason));
            } else if let Some(sc) = recipe.find_scenario(slug) {
                if sc.real_login && !parsed.allow_real_login {
                    emit_status_line(&format!(
                        "{slug}: skipped: real-login account/plan probe requires --allow-real-login"
                    ));
                } else if sc.requires_credentials && cred_source.is_none() {
                    let var = cred_env_name.unwrap_or("credential env var");
                    emit_status_line(&format!("{slug}: skipped: {var} is not set (dry-run)"));
                } else {
                    emit_status_line(&format!(
                        "{slug}: skipped: dry-run (home setup, launch, teardown verified; no model turn)"
                    ));
                }
            }
        }
        return Ok(());
    }

    let captured_date = Timestamp::now().strftime("%Y-%m-%d").to_string();
    let work_tmp = StagedWorkDir::create()?;
    let raw_root = work_tmp.path().join("raw");
    let staged_dir = work_tmp.path().join("staged");
    let report_path = work_tmp.path().join("finalize-report.json");
    isolation::create_dir_0700(&raw_root)?;
    isolation::create_dir_0700(&staged_dir)?;
    fs::create_dir_all(&parsed.out_dir)?;

    let mut lines: BTreeMap<String, String> = BTreeMap::new();
    let mut staged_slugs: Vec<String> = Vec::new();
    let mut failures = 0usize;

    for slug in &selected_slugs {
        if let Some(skip) = recipe.find_skip(slug) {
            lines.insert(slug.clone(), format!("skipped: {}", skip.reason));
            continue;
        }
        let Some(sc) = recipe.find_scenario(slug) else {
            continue;
        };
        if sc.real_login && !parsed.allow_real_login {
            lines.insert(
                slug.clone(),
                "skipped: real-login account/plan probe requires --allow-real-login".to_owned(),
            );
            continue;
        }
        if sc.requires_credentials && cred_source.is_none() {
            let var = cred_env_name.unwrap_or("credential env var");
            lines.insert(slug.clone(), format!("skipped: {var} is not set"));
            continue;
        }

        let raw_dir = raw_root.join(slug);
        match driver::run_scenario(
            &recipe,
            sc,
            &provider_bin,
            &rimz_bin,
            &real_home,
            cred_source.as_deref(),
            &version,
            &captured_date,
            &raw_dir,
        ) {
            Ok(extra_secrets) => {
                match builder::build_sample_from_raw(&recipe, sc, &raw_dir, &extra_secrets) {
                    Ok(sample_json) => {
                        let staged_file = staged_dir.join(format!("{slug}.json"));
                        let rendered = serde_json::to_string_pretty(&sample_json)?;
                        fs::write(&staged_file, format!("{rendered}\n"))?;
                        staged_slugs.push(slug.clone());
                    }
                    Err(err) => {
                        failures += 1;
                        lines.insert(slug.clone(), format!("failed: build: {err:#}"));
                    }
                }
            }
            Err(err) => {
                if is_isolation_leak(&err) {
                    return Err(err);
                }
                failures += 1;
                lines.insert(slug.clone(), format!("failed: drive: {err:#}"));
            }
        }
    }

    let finalize_err = if !staged_slugs.is_empty() {
        let res = gates::run_capture_finalize(root, &staged_dir, &parsed.out_dir, &report_path);
        apply_finalize_outcome(&staged_slugs, res, &report_path, &mut lines, &mut failures)
    } else {
        None
    };

    for slug in &selected_slugs {
        let status = lines
            .get(slug)
            .map(String::as_str)
            .unwrap_or("failed: missing outcome");
        emit_status_line(&format!("{slug}: {status}"));
    }

    if let Some(err) = finalize_err {
        return Err(err);
    }
    if failures > 0 {
        bail!("{failures} scenario(s) failed during capture");
    }
    Ok(())
}

struct StagedWorkDir {
    tmp: tempfile::TempDir,
    _guard: isolation::CleanupDirGuard,
}

impl StagedWorkDir {
    fn create() -> Result<Self> {
        let tmp = tempfile::Builder::new()
            .prefix("rimz-cap-stage-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .context("creating capture staging tempdir")?;
        let guard = isolation::CleanupDirGuard::new(tmp.path().to_path_buf());
        Ok(Self { tmp, _guard: guard })
    }

    fn path(&self) -> &Path {
        self.tmp.path()
    }
}

fn check_live_allowed(recipe: &Recipe, dry_run: bool) -> Result<()> {
    if !dry_run && recipe.dry_run_only {
        bail!(
            "live capture for `{}` is disabled: `xtask/recipes/{}.toml` sets `dry_run_only = true` until a live credential for it is approved; run with `--dry-run` to verify setup",
            recipe.adapter,
            recipe.adapter
        );
    }
    Ok(())
}

fn apply_finalize_outcome(
    staged_slugs: &[String],
    finalize_result: Result<()>,
    report_path: &Path,
    lines: &mut BTreeMap<String, String>,
    failures: &mut usize,
) -> Option<anyhow::Error> {
    if let Err(err) = finalize_result {
        let reason = format!("failed: finalize: {err:#}");
        for slug in staged_slugs {
            *failures += 1;
            lines.insert(slug.clone(), reason.clone());
        }
        return Some(err);
    }
    let parsed_report = fs::read_to_string(report_path)
        .with_context(|| format!("reading finalize report `{}`", report_path.display()))
        .and_then(|raw| serde_json::from_str::<FinalizeReport>(&raw).map_err(Into::into));
    let report = match parsed_report {
        Ok(report) => report,
        Err(err) => {
            let reason = format!("failed: finalize report: {err:#}");
            for slug in staged_slugs {
                *failures += 1;
                lines.insert(slug.clone(), reason.clone());
            }
            return Some(err);
        }
    };
    let mut seen = BTreeSet::new();
    for entry in report.entries {
        seen.insert(entry.scenario.clone());
        if entry.status == "written" {
            let path = entry.output_path.unwrap_or_default();
            lines.insert(entry.scenario, format!("written ({path})"));
        } else {
            *failures += 1;
            let reason = entry.error.unwrap_or_else(|| "finalize failed".to_owned());
            lines.insert(entry.scenario, format!("failed: {reason}"));
        }
    }
    for slug in staged_slugs {
        if !seen.contains(slug) {
            *failures += 1;
            lines.insert(slug.clone(), "failed: missing finalize outcome".to_owned());
        }
    }
    None
}

fn resolve_provider_bin(recipe: &Recipe, real_home: &Path) -> Result<PathBuf> {
    for raw in &recipe.binary.search_paths {
        let candidate = if let Some(rest) = raw.strip_prefix("~/") {
            real_home.join(rest)
        } else {
            PathBuf::from(raw)
        };
        if is_executable(&candidate) {
            return Ok(candidate);
        }
    }
    if let Some(found) = find_in_path(&recipe.binary.program) {
        return Ok(found);
    }
    bail!(
        "provider binary `{}` not found in search_paths or PATH",
        recipe.binary.program
    )
}

fn resolve_rimz_bin(root: &Path, cwd: &Path, real_home: &Path) -> Result<PathBuf> {
    let explicit = std::env::var("RIMZ_CAPTURE_BIN").ok();
    let target = files::target_dir(root);
    let path_env = std::env::var_os("PATH");
    resolve_rimz_bin_with(
        root,
        &target,
        explicit.as_deref(),
        cwd,
        real_home,
        path_env.as_deref(),
    )
}

fn resolve_rimz_bin_with(
    root: &Path,
    target_dir: &Path,
    explicit_bin: Option<&str>,
    cwd: &Path,
    real_home: &Path,
    path_env: Option<&OsStr>,
) -> Result<PathBuf> {
    if let Some(raw) = explicit_bin.map(str::trim).filter(|v| !v.is_empty()) {
        let p = resolve_user_path(cwd, real_home, raw);
        if is_executable(&p) {
            return Ok(p);
        }
        bail!(
            "RIMZ_CAPTURE_BIN `{}` is not an executable file",
            p.display()
        );
    }

    let newest_src = newest_rimz_source_mtime(root);
    let mut best_target: Option<(SystemTime, PathBuf)> = None;
    for rel in ["debug/rimz", "release/rimz"] {
        let candidate = target_dir.join(rel);
        if !is_executable(&candidate) {
            continue;
        }
        let mtime = fs::metadata(&candidate)
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if best_target
            .as_ref()
            .is_none_or(|(best_time, _)| mtime > *best_time)
        {
            best_target = Some((mtime, candidate));
        }
    }
    if let Some((bin_mtime, candidate)) = best_target {
        if let Some(src_mtime) = newest_src
            && bin_mtime < src_mtime
        {
            bail!(
                "rimz binary `{}` is older than source under `crates/rimz/src`; rebuild with `cargo build -p rimz --bin rimz --locked` or set `RIMZ_CAPTURE_BIN`",
                candidate.display()
            );
        }
        return Ok(candidate);
    }

    if let Some(found) = find_in_path_env("rimz", path_env) {
        let bin_mtime = fs::metadata(&found)
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if let Some(src_mtime) = newest_src
            && bin_mtime < src_mtime
        {
            bail!(
                "rimz binary `{}` from PATH is older than source under `crates/rimz/src`; build with `cargo build -p rimz --bin rimz --locked` or set `RIMZ_CAPTURE_BIN`",
                found.display()
            );
        }
        return Ok(found);
    }

    bail!(
        "rimz binary not found in `{}`, `{}`, `RIMZ_CAPTURE_BIN`, or PATH",
        target_dir.join("debug/rimz").display(),
        target_dir.join("release/rimz").display()
    )
}

fn newest_rimz_source_mtime(root: &Path) -> Option<SystemTime> {
    let mut newest: Option<SystemTime> = None;
    let cargo_toml = root.join("crates/rimz/Cargo.toml");
    if let Ok(meta) = fs::metadata(&cargo_toml)
        && let Ok(mtime) = meta.modified()
    {
        newest = Some(newest.map_or(mtime, |cur| cur.max(mtime)));
    }
    let src_dir = root.join("crates/rimz/src");
    if src_dir.is_dir() {
        walk_newest_mtime(&src_dir, &mut newest);
    }
    newest
}

fn walk_newest_mtime(dir: &Path, newest: &mut Option<SystemTime>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_newest_mtime(&path, newest);
        } else if meta.is_file()
            && let Ok(mtime) = meta.modified()
        {
            *newest = Some(newest.map_or(mtime, |cur| cur.max(mtime)));
        }
    }
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    find_in_path_env(program, Some(path_var.as_os_str()))
}

fn find_in_path_env(program: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = path_env?;
    for dir in std::env::split_paths(path_var) {
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

fn is_isolation_leak(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.is::<isolation::IsolationLeakError>())
}

fn probe_provider_version(
    recipe: &Recipe,
    provider_bin: &Path,
    rimz_bin: &Path,
    real_home: &Path,
) -> Result<String> {
    let isolated = isolation::IsolatedHome::create(recipe, None, real_home)?;
    let env = isolated.build_env(
        recipe,
        None,
        provider_bin,
        rimz_bin,
        None,
        false,
        &BTreeMap::new(),
    );
    let output_result = Command::new(provider_bin)
        .args(&recipe.binary.version_args)
        .current_dir(&isolated.workspace)
        .env_clear()
        .envs(&env)
        .output()
        .with_context(|| {
            format!(
                "running version probe `{}` {:?}",
                provider_bin.display(),
                recipe.binary.version_args
            )
        });
    let teardown_result = isolated.teardown_and_verify(recipe);
    teardown_result?;
    let output = output_result?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() {
        bail!(
            "version probe `{}` {:?} failed ({}): {}",
            provider_bin.display(),
            recipe.binary.version_args,
            output.status,
            combined.trim()
        );
    }
    extract_semver(&combined).ok_or_else(|| {
        anyhow::anyhow!(
            "could not parse semver from `{}` version output: `{}`",
            provider_bin.display(),
            combined.trim()
        )
    })
}

fn extract_semver(text: &str) -> Option<String> {
    for token in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')')) {
        let trimmed = token.trim_start_matches('v').trim_end_matches('.');
        if trimmed.is_empty() {
            continue;
        }
        if semver::Version::parse(trimmed).is_ok() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn parses_required_and_optional_capture_arguments() {
        let cwd = Path::new("/work");
        let parsed = parse_capture_args(
            cwd,
            &vec_args(&[
                "grok",
                "--scenario",
                "turn_ends",
                "--scenario=context_fill",
                "--out",
                "out/staged",
                "--dry-run",
            ]),
        )
        .unwrap();
        assert_eq!(
            parsed,
            CaptureArgs {
                adapter: "grok".to_owned(),
                scenarios: vec!["turn_ends".to_owned(), "context_fill".to_owned()],
                out_dir: PathBuf::from("/work/out/staged"),
                dry_run: true,
                allow_real_login: false,
            }
        );

        let abs = parse_capture_args(
            cwd,
            &vec_args(&["opencode", "--out=/abs/out", "--allow-real-login"]),
        )
        .unwrap();
        assert_eq!(abs.adapter, "opencode");
        assert!(abs.scenarios.is_empty());
        assert_eq!(abs.out_dir, PathBuf::from("/abs/out"));
        assert!(!abs.dry_run);
        assert!(abs.allow_real_login);
    }

    #[test]
    fn rejects_invalid_capture_arguments() {
        let cwd = Path::new("/work");
        for bad in [
            vec_args(&[]),
            vec_args(&["grok"]),
            vec_args(&["--out", "/tmp/x"]),
            vec_args(&["grok", "--out", "/tmp/x", "--out", "/tmp/y"]),
            vec_args(&["grok", "--scenario", "--out", "/tmp/x"]),
            vec_args(&["grok", "--unknown", "--out", "/tmp/x"]),
            vec_args(&["grok", "extra", "--out", "/tmp/x"]),
            vec_args(&["../grok", "--out", "/tmp/x"]),
        ] {
            assert!(
                parse_capture_args(cwd, &bad).is_err(),
                "expected invalid args error for {bad:?}"
            );
        }
    }

    #[test]
    fn is_isolation_leak_matches_typed_error_not_message_text() {
        let direct: anyhow::Error = isolation::IsolationLeakError::new("direct").into();
        assert!(is_isolation_leak(&direct));

        let wrapped =
            Err::<(), anyhow::Error>(isolation::IsolationLeakError::new("wrapped").into())
                .context("tearing down scenario")
                .context("running capture")
                .unwrap_err();
        assert!(is_isolation_leak(&wrapped));

        let spoofed = anyhow::anyhow!("provider stderr mentioned isolation leak in text");
        assert!(
            !is_isolation_leak(&spoofed),
            "plain string message must not trigger isolation-leak abort"
        );
    }

    #[test]
    fn probe_provider_version_uses_isolated_home_and_catches_leaks() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_real_home = tmp.path().join("real-home");
        let real_demo = fake_real_home.join(".demo");
        fs::create_dir_all(&real_demo).unwrap();

        let env_dump = tmp.path().join("env.txt");
        let probe_bin = tmp.path().join("fake-demo");
        fs::write(
            &probe_bin,
            format!(
                "#!/bin/sh\nenv > \"{}\"\necho \"demo 1.2.3\"\n",
                env_dump.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&probe_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let recipe = Recipe::parse(
            r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"

[binary]
program = "demo"
version_args = ["--version"]

[isolation]
provider_home_rel = ".demo"
provider_home_env = "DEMO_HOME"
init_git = false
real_home_leak_dirs = [".demo"]

[isolation.base_env]
DEMO_CFG = "{{provider_home}}/cfg"

[credentials]

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
"#,
        )
        .unwrap();

        let ver =
            probe_provider_version(&recipe, &probe_bin, Path::new("/bin/true"), &fake_real_home)
                .unwrap();
        assert_eq!(ver, "1.2.3");

        let dumped = fs::read_to_string(&env_dump).unwrap();
        let vars: BTreeMap<&str, &str> = dumped
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect();
        let home = vars.get("HOME").copied().expect("HOME set");
        assert_ne!(home, fake_real_home.to_string_lossy());
        let provider_home = vars.get("DEMO_HOME").copied().expect("DEMO_HOME set");
        assert_eq!(provider_home, format!("{home}/.demo"));
        assert_eq!(
            vars.get("DEMO_CFG").copied(),
            Some(format!("{provider_home}/cfg").as_str())
        );
        assert!(vars.contains_key("XDG_RUNTIME_DIR"));
        assert!(vars.contains_key("RIMZ_HOME"));

        let leaky_bin = tmp.path().join("leaky-demo");
        fs::write(
            &leaky_bin,
            format!(
                "#!/bin/sh\necho leak > \"{}\"\necho \"demo 1.2.3\"\n",
                real_demo.join("leaked.txt").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&leaky_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let err =
            probe_provider_version(&recipe, &leaky_bin, Path::new("/bin/true"), &fake_real_home)
                .unwrap_err();
        assert!(
            is_isolation_leak(&err),
            "version probe leak must return IsolationLeakError, got: {err:#}"
        );
    }

    #[test]
    fn parse_capture_args_dedupes_repeated_scenarios_preserving_order() {
        let cwd = Path::new("/work");
        let parsed = parse_capture_args(
            cwd,
            &vec_args(&[
                "grok",
                "--scenario",
                "turn_ends",
                "--scenario=context_fill",
                "--scenario",
                "turn_ends",
                "--out",
                "/tmp/out",
            ]),
        )
        .unwrap();
        assert_eq!(
            parsed.scenarios,
            vec!["turn_ends".to_owned(), "context_fill".to_owned()]
        );
    }

    #[test]
    fn apply_finalize_outcome_preserves_prior_statuses_and_marks_staged_on_error() {
        let mut lines = BTreeMap::from([
            ("skipped_one".to_owned(), "skipped: unsupported".to_owned()),
            (
                "failed_drive".to_owned(),
                "failed: drive: timed out".to_owned(),
            ),
        ]);
        let mut failures = 1usize;
        let err = apply_finalize_outcome(
            &["turn_ends".to_owned(), "context_fill".to_owned()],
            Err(anyhow::anyhow!("nextest crashed")),
            Path::new("/nonexistent/report.json"),
            &mut lines,
            &mut failures,
        )
        .expect("finalize failure must return error");
        assert!(err.to_string().contains("nextest crashed"));
        assert_eq!(failures, 3);
        assert_eq!(
            lines.get("skipped_one").map(String::as_str),
            Some("skipped: unsupported")
        );
        assert_eq!(
            lines.get("failed_drive").map(String::as_str),
            Some("failed: drive: timed out")
        );
        assert!(
            lines
                .get("turn_ends")
                .is_some_and(|s| s.contains("failed: finalize: nextest crashed"))
        );
        assert!(
            lines
                .get("context_fill")
                .is_some_and(|s| s.contains("failed: finalize: nextest crashed"))
        );
    }

    #[test]
    fn resolve_rimz_bin_errors_on_non_executable_override_honors_target_dir_and_rejects_stale() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let target = tmp.path().join("custom-target");
        let real_home = tmp.path().join("home");
        fs::create_dir_all(root.join("crates/rimz/src")).unwrap();
        fs::create_dir_all(target.join("debug")).unwrap();
        fs::create_dir_all(&real_home).unwrap();

        let non_exec = tmp.path().join("not-exec");
        fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();

        let err = resolve_rimz_bin_with(
            &root,
            &target,
            Some(&non_exec.to_string_lossy()),
            tmp.path(),
            &real_home,
            None,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("RIMZ_CAPTURE_BIN"),
            "non-executable RIMZ_CAPTURE_BIN must fail, got: {err:#}"
        );

        let target_bin = target.join("debug/rimz");
        fs::write(&target_bin, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755)).unwrap();

        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(root.join("crates/rimz/src/lib.rs"), "pub fn x() {}\n").unwrap();

        let stale_err =
            resolve_rimz_bin_with(&root, &target, None, tmp.path(), &real_home, None).unwrap_err();
        assert!(
            stale_err.to_string().contains("older than source"),
            "stale target binary must be refused, got: {stale_err:#}"
        );

        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&target_bin, "#!/bin/sh\n# fresh\n").unwrap();
        fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let resolved =
            resolve_rimz_bin_with(&root, &target, None, tmp.path(), &real_home, None).unwrap();
        assert_eq!(resolved, target_bin);
    }

    #[test]
    fn resolve_user_path_expands_tilde_and_relative_paths() {
        let cwd = Path::new("/work/sub");
        let home = Path::new("/home/tester");
        assert_eq!(
            resolve_user_path(cwd, home, "~/.grok/auth.json"),
            PathBuf::from("/home/tester/.grok/auth.json")
        );
        assert_eq!(
            resolve_user_path(cwd, home, "creds/auth.json"),
            PathBuf::from("/work/sub/creds/auth.json")
        );
        assert_eq!(
            resolve_user_path(cwd, home, "/abs/auth.json"),
            PathBuf::from("/abs/auth.json")
        );
    }

    #[test]
    fn apply_finalize_outcome_counts_missing_staged_slug_as_failure() {
        let dir = tempfile::tempdir().unwrap();
        let report_path = dir.path().join("report.json");
        fs::write(
            &report_path,
            r#"{"entries":[{"scenario":"turn_ends","status":"written","output_path":"/out/turn_ends.json"}]}"#,
        )
        .unwrap();

        let mut lines = BTreeMap::new();
        let mut failures = 0usize;
        let err = apply_finalize_outcome(
            &["turn_ends".to_owned(), "context_fill".to_owned()],
            Ok(()),
            &report_path,
            &mut lines,
            &mut failures,
        );
        assert!(err.is_none());
        assert_eq!(
            failures, 1,
            "missing staged slug in finalize report must increment failures"
        );
        assert!(
            lines
                .get("context_fill")
                .is_some_and(|s| s.starts_with("failed:")),
            "missing staged slug must record failed status line: {lines:?}"
        );
    }

    #[test]
    fn dry_run_only_refuses_live_capture_and_allows_dry_run() {
        let recipe = Recipe::parse(
            r#"
adapter = "demo"
display_name = "Demo"
citation_doc = "docs/externals/agent-adapter/demo-reference.md"
dry_run_only = true

[binary]
program = "demo"

[isolation]

[credentials]
mode = "none"

[hooks]
route = "none"

[drive]

[builder]

[[scenarios]]
slug = "turn_ends"
requires_credentials = false
"#,
        )
        .unwrap();

        let err = check_live_allowed(&recipe, false).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("dry_run_only"),
            "expected refusal naming dry_run_only, got: {msg}"
        );
        check_live_allowed(&recipe, true).unwrap();
    }
}
