use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::{Value, json};

use super::builder::{RawEvent, RawMeta, RawProbe, scrub_diagnostic_text};
use super::isolation::{
    CleanupPgidGuard, IsolatedHome, create_dir_0700, register_cleanup_tmux,
    unregister_cleanup_tmux, write_file_with_mode,
};
use super::recipe::{
    HookRouteKind, LogoutLineGuard, PathRoot, Recipe, ScenarioMode, ScenarioRecipe, SnapshotSpec,
    StepAction, ensure_no_logout,
};
use super::recorder::{
    RecorderConfig, backup_sqlite_file, current_seq, install_recorder_shim, path_root_tag,
    record_manual_snapshot,
};

const TMUX_SOCKET: &str = "cap";
const TMUX_SESSION: &str = "s";
const TMUX_PANE: &str = "s:0.0";

#[derive(Debug)]
pub(crate) struct DryRunSummary {
    pub(crate) hooks_installed: bool,
    pub(crate) hooks_observed: usize,
    pub(crate) pane_non_empty_lines: usize,
    pub(crate) ready_signal: String,
}

struct TmuxSession {
    tmux_tmpdir: PathBuf,
    socket: String,
    pane_pid: Option<u32>,
    stopped: bool,
}

impl TmuxSession {
    #[expect(
        clippy::too_many_arguments,
        reason = "private tmux launch takes geometry, hold duration, plain and secret env maps, and command"
    )]
    fn start(
        isolated: &IsolatedHome,
        workspace: &Path,
        cols: u16,
        rows: u16,
        exit_hold_ms: u64,
        plain_env: &BTreeMap<String, String>,
        secret_env: &BTreeMap<String, String>,
        program: &Path,
        args: &[String],
    ) -> Result<Self> {
        let secret_keys: Vec<&str> = secret_env.keys().map(String::as_str).collect();
        let launch_script = isolated.scratch_root.join("launch.sh");
        write_launch_script(
            &launch_script,
            workspace,
            exit_hold_ms,
            plain_env,
            &secret_keys,
            program,
            args,
        )?;

        let mut session = Self {
            tmux_tmpdir: isolated.tmux_tmpdir.clone(),
            socket: TMUX_SOCKET.to_owned(),
            pane_pid: None,
            stopped: false,
        };

        let _ = session.tmux_cmd(&["kill-server"]).output();

        let cols_str = cols.max(120).to_string();
        let rows_str = rows.max(30).to_string();
        let ws_str = workspace.to_string_lossy().into_owned();
        let script_str = launch_script.to_string_lossy().into_owned();

        let mut new_session = session.tmux_cmd(&[
            "new-session",
            "-d",
            "-s",
            TMUX_SESSION,
            "-x",
            &cols_str,
            "-y",
            &rows_str,
            "-c",
            &ws_str,
            "/bin/sh",
            &script_str,
        ]);
        for (k, v) in secret_env {
            new_session.env(k, v);
        }
        let output = new_session
            .output()
            .context("starting private tmux session")?;

        if !output.status.success() {
            bail!(
                "private tmux new-session failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        register_cleanup_tmux(&session.tmux_tmpdir, &session.socket);

        let _ = session
            .tmux_cmd(&["set-option", "-g", "extended-keys", "on"])
            .output();
        let _ = session
            .tmux_cmd(&["set-option", "-g", "extended-keys-format", "csi-u"])
            .output();
        let _ = session
            .tmux_cmd(&["set-option", "-g", "escape-time", "10"])
            .output();

        if let Ok(pid_out) = session
            .tmux_cmd(&["list-panes", "-t", TMUX_SESSION, "-F", "#{pane_pid}"])
            .output()
            && pid_out.status.success()
        {
            let text = String::from_utf8_lossy(&pid_out.stdout);
            session.pane_pid = text
                .trim()
                .lines()
                .next()
                .and_then(|s| s.trim().parse().ok());
        }

        Ok(session)
    }

    fn tmux_cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("tmux");
        cmd.env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env("TMUX_TMPDIR", &self.tmux_tmpdir)
            .args(["-L", &self.socket, "-f", "/dev/null"])
            .args(args)
            .stdin(Stdio::null());
        cmd
    }

    fn is_alive(&self) -> bool {
        self.tmux_cmd(&["has-session", "-t", TMUX_SESSION])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn capture_pane(&self) -> String {
        match self
            .tmux_cmd(&["capture-pane", "-p", "-J", "-t", TMUX_PANE])
            .output()
        {
            Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
            _ => String::new(),
        }
    }

    fn send_text(&self, text: &str, submit: bool, delay_ms: u64) -> Result<()> {
        let out = self
            .tmux_cmd(&["send-keys", "-t", TMUX_PANE, "-l", "--", text])
            .output()
            .context("sending literal text to private tmux pane")?;
        if !out.status.success() {
            bail!(
                "tmux send-keys -l failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        if submit {
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            self.send_keys(&["Enter".to_owned()])?;
        }
        Ok(())
    }

    fn send_keys(&self, keys: &[String]) -> Result<()> {
        for key in keys {
            let out = self
                .tmux_cmd(&["send-keys", "-t", TMUX_PANE, key])
                .output()
                .with_context(|| format!("sending tmux key `{key}`"))?;
            if !out.status.success() {
                bail!(
                    "tmux send-keys `{key}` failed ({}): {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        Ok(())
    }

    fn kill_pane_process(&self, signal: &str) {
        if let Some(pid) = self.pane_pid {
            signal_process_tree(pid, signal);
        }
    }

    fn force_stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        let tracked = self
            .pane_pid
            .map(collect_descendant_pids)
            .unwrap_or_default();
        if !tracked.is_empty() {
            signal_collected_tree(&tracked, "KILL");
        }
        let _ = self.tmux_cmd(&["kill-server"]).output();
        unregister_cleanup_tmux(&self.tmux_tmpdir, &self.socket);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !self.is_alive() && !tracked.iter().any(|(pid, _)| pid_alive(*pid)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        if let Some(pid) = self.pane_pid {
            stop_process_tree(pid, Duration::from_secs(3));
        }
        let _ = self.tmux_cmd(&["kill-server"]).output();
        unregister_cleanup_tmux(&self.tmux_tmpdir, &self.socket);
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.is_alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for TmuxSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn collect_descendant_pids(root_pid: u32) -> Vec<(u32, u32)> {
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    let mut pgids: BTreeMap<u32, u32> = BTreeMap::new();

    if let Ok(output) = Command::new("ps")
        .args(["-eo", "pid=,ppid=,pgid="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines() {
            let mut cols = line.split_whitespace();
            let (Some(pid_s), Some(ppid_s), Some(pgid_s)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            let (Ok(pid), Ok(ppid), Ok(pgid)) = (
                pid_s.parse::<u32>(),
                ppid_s.parse::<u32>(),
                pgid_s.parse::<u32>(),
            ) else {
                continue;
            };
            children.entry(ppid).or_default().push(pid);
            pgids.insert(pid, pgid);
        }
    }

    let mut ordered = Vec::new();
    let mut visited = BTreeSet::new();
    fn visit(
        pid: u32,
        children: &BTreeMap<u32, Vec<u32>>,
        pgids: &BTreeMap<u32, u32>,
        visited: &mut BTreeSet<u32>,
        ordered: &mut Vec<(u32, u32)>,
    ) {
        if !visited.insert(pid) {
            return;
        }
        if let Some(kids) = children.get(&pid) {
            for &kid in kids {
                visit(kid, children, pgids, visited, ordered);
            }
        }
        let pgid = pgids.get(&pid).copied().unwrap_or(pid);
        ordered.push((pid, pgid));
    }

    visit(root_pid, &children, &pgids, &mut visited, &mut ordered);
    ordered
}

fn signal_collected_tree(tree: &[(u32, u32)], signal: &str) {
    if tree.is_empty() {
        return;
    }
    let sig_arg = if signal.starts_with('-') {
        signal.to_owned()
    } else {
        format!("-{}", signal.strip_prefix("SIG").unwrap_or(signal))
    };
    let tree_pids: BTreeSet<u32> = tree.iter().map(|(p, _)| *p).collect();

    let mut targets: Vec<String> = tree.iter().map(|(p, _)| p.to_string()).collect();
    let mut seen_pgids = BTreeSet::new();
    for &(_, pgid) in tree {
        if tree_pids.contains(&pgid) && seen_pgids.insert(pgid) {
            targets.push(format!("-{pgid}"));
        }
    }

    let _ = Command::new("kill")
        .arg(&sig_arg)
        .arg("--")
        .args(&targets)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn signal_process_tree(pid: u32, signal: &str) {
    let tree = collect_descendant_pids(pid);
    signal_collected_tree(&tree, signal);
}

fn wait_and_kill_tree(tracked: &[(u32, u32)], term_wait: Duration) {
    let deadline = Instant::now() + term_wait;
    while Instant::now() < deadline {
        if !tracked.iter().any(|(pid, _)| pid_alive(*pid)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut remaining = Vec::new();
    let mut seen = BTreeSet::new();
    for &(pid, _) in tracked {
        if pid_alive(pid) {
            for entry in collect_descendant_pids(pid) {
                if seen.insert(entry.0) {
                    remaining.push(entry);
                }
            }
        }
    }
    for &entry in tracked {
        if seen.insert(entry.0) {
            remaining.push(entry);
        }
    }
    signal_collected_tree(&remaining, "KILL");

    let kill_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < kill_deadline {
        if !remaining.iter().any(|(pid, _)| pid_alive(*pid)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn stop_process_tree(root_pid: u32, term_wait: Duration) {
    let tracked = collect_descendant_pids(root_pid);
    signal_collected_tree(&tracked, "TERM");
    wait_and_kill_tree(&tracked, term_wait);
}

fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn is_valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn write_launch_script(
    script_path: &Path,
    workspace: &Path,
    exit_hold_ms: u64,
    plain_env: &BTreeMap<String, String>,
    inherited_env_keys: &[&str],
    program: &Path,
    args: &[String],
) -> Result<()> {
    for key in inherited_env_keys {
        if !is_valid_env_name(key) {
            bail!("invalid environment variable name `{key}`");
        }
    }
    for key in plain_env.keys() {
        if !is_valid_env_name(key) {
            bail!("invalid environment variable name `{key}`");
        }
    }

    let mut lines = Vec::new();
    lines.push("#!/bin/sh".to_owned());
    let ws_q = shlex_quote(&workspace.to_string_lossy())?;
    lines.push(format!("cd {ws_q} || exit 1"));

    let mut inner = vec![
        "_cap_vars=$(PATH=/usr/local/bin:/usr/bin:/bin awk 'BEGIN{for(k in ENVIRON) if (k ~ /^[A-Za-z_][A-Za-z0-9_]*$/) print k}') || exit 1"
            .to_owned(),
        "[ -n \"$_cap_vars\" ] || exit 1".to_owned(),
        "IFS='\n'".to_owned(),
        "for _cap_k in $_cap_vars; do".to_owned(),
    ];
    if inherited_env_keys.is_empty() {
        inner.push("  unset \"$_cap_k\" 2>/dev/null || true".to_owned());
    } else {
        inner.push("  case \"$_cap_k\" in".to_owned());
        inner.push(format!("    {}) ;;", inherited_env_keys.join("|")));
        inner.push("    *) unset \"$_cap_k\" 2>/dev/null || true ;;".to_owned());
        inner.push("  esac".to_owned());
    }
    inner.push("done".to_owned());
    inner.push("unset _cap_k _cap_vars IFS".to_owned());

    for (k, v) in plain_env {
        if inherited_env_keys.contains(&k.as_str()) {
            continue;
        }
        let pair = format!("{k}={v}");
        inner.push(format!("export {}", shlex_quote(&pair)?));
    }

    let mut exec_cmd = vec!["exec".to_owned(), shlex_quote(&program.to_string_lossy())?];
    for arg in args {
        exec_cmd.push(shlex_quote(arg)?);
    }
    inner.push(exec_cmd.join(" "));

    if exit_hold_ms > 0 {
        lines.push("(".to_owned());
        for line in inner {
            lines.push(format!("  {line}"));
        }
        lines.push(")".to_owned());
        lines.push("rc=$?".to_owned());
        let secs = format!("{:.3}", exit_hold_ms as f64 / 1000.0);
        lines.push(format!("sleep {secs}"));
        lines.push("exit $rc".to_owned());
    } else {
        lines.extend(inner);
    }

    let content = format!("{}\n", lines.join("\n"));
    write_file_with_mode(script_path, content.as_bytes(), 0o700)
        .with_context(|| format!("writing launch script `{}`", script_path.display()))?;
    Ok(())
}

fn shlex_quote(value: &str) -> Result<String> {
    shlex::try_quote(value)
        .map(|cow| cow.into_owned())
        .map_err(|err| anyhow::anyhow!("quoting shell argument: {err}"))
}

fn is_credential_file(recipe: &Recipe, root: PathRoot, rel_path: &str) -> bool {
    let Some(cred_rel) = recipe.credentials.dest_rel_path.as_deref() else {
        return false;
    };
    recipe.credentials.dest_root == root
        && rel_path.trim_start_matches("./") == cred_rel.trim_start_matches("./")
}

fn filter_snapshot_specs(recipe: &Recipe, keep_credential: bool) -> Vec<SnapshotSpec> {
    recipe
        .hooks
        .snapshot_files
        .iter()
        .filter(|spec| {
            keep_credential
                || (!spec.credential && !is_credential_file(recipe, spec.root, &spec.glob))
        })
        .cloned()
        .collect()
}

pub(crate) fn dry_run_probe(
    recipe: &Recipe,
    provider_bin: &Path,
    rimz_bin: &Path,
    real_home: &Path,
) -> Result<DryRunSummary> {
    let isolated = IsolatedHome::create(recipe, None, real_home)?;
    let mut tmux: Option<TmuxSession> = None;

    let probe_result = (|| -> Result<DryRunSummary> {
        let raw_dir = isolated.scratch_root.join("dry-run-raw");
        create_dir_0700(&raw_dir)?;

        let recorder_cfg = RecorderConfig {
            raw_dir: raw_dir.clone(),
            home: isolated.home.clone(),
            provider_home: isolated.provider_home.clone(),
            workspace: isolated.workspace.clone(),
            rimz_bin: rimz_bin.to_path_buf(),
            forward_to_rimz: recipe.hooks.forward_to_rimz,
            snapshot_files: filter_snapshot_specs(recipe, false),
            transcript_globs: recipe.builder.transcript_globs.clone(),
        };
        let shim_name = recipe.hooks.shim_name.as_deref().unwrap_or("rimz");
        let (shim_path, _) = install_recorder_shim(&isolated.shim_bin, shim_name, &recorder_cfg)?;
        let shim_opt = (recipe.hooks.route != HookRouteKind::None).then_some(shim_path.as_path());

        let hooks_installed = !recipe.hooks.install_command.is_empty();
        isolated.install_hooks(recipe, None, provider_bin, rimz_bin, shim_opt)?;

        let env = isolated.build_env(
            recipe,
            None,
            provider_bin,
            rimz_bin,
            shim_opt,
            false,
            &BTreeMap::new(),
        );
        let mut tpl_vars = BTreeMap::new();
        tpl_vars.insert(
            "provider_bin".to_owned(),
            provider_bin.to_string_lossy().into_owned(),
        );
        tpl_vars.insert(
            "rimz_bin".to_owned(),
            rimz_bin.to_string_lossy().into_owned(),
        );
        let raw_launch_args = recipe
            .drive
            .dry_run_args
            .as_deref()
            .unwrap_or(&recipe.drive.default_args);
        let launch_args: Vec<String> = raw_launch_args
            .iter()
            .map(|a| isolated.render_template(a, &tpl_vars))
            .collect();
        let arg_refs: Vec<&str> = launch_args.iter().map(String::as_str).collect();
        ensure_no_logout(
            recipe.credentials.forbid_logout,
            "dry_run launch",
            &arg_refs,
        )?;

        let empty_secrets = BTreeMap::new();
        let dry_exit_hold_ms = recipe.drive.exit_hold_ms.min(300);
        tmux = Some(TmuxSession::start(
            &isolated,
            &isolated.workspace,
            recipe.drive.cols,
            recipe.drive.rows,
            dry_exit_hold_ms,
            &env,
            &empty_secrets,
            provider_bin,
            &launch_args,
        )?);
        let session = tmux
            .as_ref()
            .expect("tmux session was just constructed above");

        let timeout = Duration::from_secs(recipe.drive.dry_run_timeout_secs.max(5));
        let start = Instant::now();
        let mut ready_signal = String::new();
        let mut last_pane = String::new();

        while start.elapsed() < timeout {
            let pane = session.capture_pane();
            if !pane.trim().is_empty() {
                last_pane = pane.clone();
            }
            let events = read_raw_events(&raw_dir);
            if !session.is_alive() {
                let tail = scrub_tail_lines(tail_preview(last_pane.as_bytes(), 6), &[]);
                bail!(
                    "dry-run launch for `{}` exited before becoming ready (hooks={}, pane_tail={tail:?})",
                    recipe.adapter,
                    events.len()
                );
            }
            if let Some(expected_hook) = recipe.drive.ready_hook.as_deref()
                && events
                    .iter()
                    .any(|ev| ev.channel == "hook" && ev.event.as_deref() == Some(expected_hook))
            {
                ready_signal = format!("hook:{expected_hook}");
                break;
            }
            if let Some(expected_pane) = recipe.drive.ready_pane.as_deref()
                && pane.contains(expected_pane)
            {
                ready_signal = format!("pane:{expected_pane}");
                break;
            }
            let non_empty_lines = pane.lines().filter(|l| !l.trim().is_empty()).count();
            if non_empty_lines >= 2 && start.elapsed() >= Duration::from_millis(1500) {
                ready_signal = "pane-rendered".to_owned();
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }

        if ready_signal.is_empty() {
            let pane = session.capture_pane();
            if !pane.trim().is_empty() {
                last_pane = pane;
            }
            if session.is_alive() && !last_pane.trim().is_empty() {
                ready_signal = "pane-alive".to_owned();
            } else if session.is_alive() {
                bail!(
                    "dry-run launch for `{}` stayed alive with no pane output or ready hook within {}s",
                    recipe.adapter,
                    timeout.as_secs()
                );
            } else {
                bail!(
                    "dry-run launch for `{}` exited without reaching ready state within {}s",
                    recipe.adapter,
                    timeout.as_secs()
                );
            }
        }

        let settle = Duration::from_millis(recipe.drive.ready_settle_ms.min(500))
            .max(Duration::from_millis(dry_exit_hold_ms + 200));
        std::thread::sleep(settle);
        if !session.is_alive() {
            let tail = scrub_tail_lines(tail_preview(last_pane.as_bytes(), 6), &[]);
            bail!(
                "dry-run launch for `{}` exited after reaching `{ready_signal}` (pane_tail={tail:?})",
                recipe.adapter
            );
        }

        if session.is_alive() {
            if let Some(quit_text) = recipe.drive.quit_text.as_deref() {
                let _ = session.send_text(quit_text, true, 150);
                std::thread::sleep(Duration::from_millis(400));
            } else if !recipe.drive.quit_keys.is_empty() {
                let _ = session.send_keys(&recipe.drive.quit_keys);
                std::thread::sleep(Duration::from_millis(400));
            }
        }

        let hooks_observed = read_raw_events(&raw_dir)
            .iter()
            .filter(|ev| matches!(ev.channel.as_str(), "hook" | "statusline" | "mod"))
            .count();
        let pane_non_empty_lines = last_pane
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count();

        Ok(DryRunSummary {
            hooks_installed,
            hooks_observed,
            pane_non_empty_lines,
            ready_signal,
        })
    })();

    if let Some(mut active) = tmux {
        active.stop();
    }
    let teardown_result = isolated.teardown_and_verify(recipe);
    teardown_result?;
    probe_result
}

#[expect(
    clippy::too_many_arguments,
    reason = "scenario driver receives recipe, binaries, credentials, metadata, and raw output dir"
)]
pub(crate) fn run_scenario(
    recipe: &Recipe,
    scenario: &ScenarioRecipe,
    provider_bin: &Path,
    rimz_bin: &Path,
    real_home: &Path,
    cred_source: Option<&Path>,
    version: &str,
    captured_date: &str,
    raw_dir: &Path,
) -> Result<Vec<String>> {
    if raw_dir.exists() {
        fs::remove_dir_all(raw_dir)?;
    }
    create_dir_0700(raw_dir)?;

    let mut isolated = IsolatedHome::create(recipe, Some(scenario), real_home)?;
    let mut tmux: Option<TmuxSession> = None;

    let run_result = (|| -> Result<()> {
        let recorder_cfg = RecorderConfig {
            raw_dir: raw_dir.to_path_buf(),
            home: isolated.home.clone(),
            provider_home: isolated.provider_home.clone(),
            workspace: isolated.workspace.clone(),
            rimz_bin: rimz_bin.to_path_buf(),
            forward_to_rimz: recipe.hooks.forward_to_rimz,
            snapshot_files: filter_snapshot_specs(recipe, scenario.keep_credential),
            transcript_globs: recipe.builder.transcript_globs.clone(),
        };

        let use_hooks = scenario
            .install_hooks
            .unwrap_or(recipe.hooks.route != HookRouteKind::None);
        let shim_path = if use_hooks && recipe.hooks.route != HookRouteKind::None {
            let shim_name = recipe.hooks.shim_name.as_deref().unwrap_or("rimz");
            let (path, _) = install_recorder_shim(&isolated.shim_bin, shim_name, &recorder_cfg)?;
            Some(path)
        } else {
            None
        };

        if use_hooks {
            isolated.install_hooks(
                recipe,
                Some(scenario),
                provider_bin,
                rimz_bin,
                shim_path.as_deref(),
            )?;
        }

        apply_scenario_config_overlays(&isolated, recipe, scenario)?;

        if scenario.requires_credentials {
            let Some(source) = cred_source else {
                bail!(
                    "scenario `{}` requires credentials but no credential source path was supplied",
                    scenario.slug
                );
            };
            isolated.stage_credentials(recipe, scenario, source, provider_bin, rimz_bin)?;
        }

        let mut prompts: Vec<String> = Vec::new();
        let mut preserve_seq: Option<u64> = None;
        let mut preserve_probes: Option<usize> = None;
        let mut files_snapshotted_at_truncate = false;
        let mut last_seq: u64 = 0;
        let mut probe_idx: usize = 0;
        let mut logout_guard = LogoutLineGuard::new(recipe.credentials.forbid_logout);

        let base_vars = |raw_dir: &Path, isolated: &IsolatedHome| -> BTreeMap<String, String> {
            let mut vars = BTreeMap::new();
            vars.insert("captured_date".to_owned(), captured_date.to_owned());
            vars.insert(
                "provider_bin".to_owned(),
                provider_bin.to_string_lossy().into_owned(),
            );
            vars.insert(
                "rimz_bin".to_owned(),
                rimz_bin.to_string_lossy().into_owned(),
            );
            if let Some(sid) = latest_session_id(raw_dir, isolated, recipe) {
                vars.insert("session_id".to_owned(), sid);
            }
            vars
        };

        let needs_autostart = scenario.mode == ScenarioMode::Tmux
            && !matches!(
                scenario.steps.first(),
                Some(StepAction::Start { .. } | StepAction::RunHeadless { .. })
            );
        if needs_autostart {
            let vars = base_vars(raw_dir, &isolated);
            tmux = Some(start_tmux_for_scenario(
                &isolated,
                recipe,
                scenario,
                provider_bin,
                rimz_bin,
                shim_path.as_deref(),
                &[],
                &BTreeMap::new(),
                None,
                false,
                &vars,
            )?);
            last_seq = wait_for_ready(
                &tmux,
                raw_dir,
                recipe,
                0,
                use_hooks,
                &isolated.extra_secrets,
            )?;
        }

        for step in &scenario.steps {
            let vars = base_vars(raw_dir, &isolated);
            match step {
                StepAction::Start {
                    args,
                    env,
                    workspace,
                    replace_default_args,
                } => {
                    logout_guard.reset();
                    if let Some(mut active) = tmux.take() {
                        active.stop();
                    }
                    let rendered_args: Vec<String> = args
                        .iter()
                        .map(|a| isolated.render_template(a, &vars))
                        .collect();
                    let refs: Vec<&str> = rendered_args.iter().map(String::as_str).collect();
                    ensure_no_logout(recipe.credentials.forbid_logout, "Start", &refs)?;
                    let before_seq = current_seq(raw_dir);
                    tmux = Some(start_tmux_for_scenario(
                        &isolated,
                        recipe,
                        scenario,
                        provider_bin,
                        rimz_bin,
                        shim_path.as_deref(),
                        &rendered_args,
                        env,
                        workspace.as_deref(),
                        *replace_default_args,
                        &vars,
                    )?);
                    last_seq = wait_for_ready(
                        &tmux,
                        raw_dir,
                        recipe,
                        before_seq,
                        use_hooks,
                        &isolated.extra_secrets,
                    )?;
                }
                StepAction::Restart {
                    args,
                    env,
                    replace_default_args,
                } => {
                    logout_guard.reset();
                    if let Some(mut active) = tmux.take() {
                        active.stop();
                    }
                    let rendered_args: Vec<String> = args
                        .iter()
                        .map(|a| isolated.render_template(a, &vars))
                        .collect();
                    let refs: Vec<&str> = rendered_args.iter().map(String::as_str).collect();
                    ensure_no_logout(recipe.credentials.forbid_logout, "Restart", &refs)?;
                    let before_seq = current_seq(raw_dir);
                    tmux = Some(start_tmux_for_scenario(
                        &isolated,
                        recipe,
                        scenario,
                        provider_bin,
                        rimz_bin,
                        shim_path.as_deref(),
                        &rendered_args,
                        env,
                        None,
                        *replace_default_args,
                        &vars,
                    )?);
                    last_seq = wait_for_ready(
                        &tmux,
                        raw_dir,
                        recipe,
                        before_seq,
                        use_hooks,
                        &isolated.extra_secrets,
                    )?;
                }
                StepAction::RunHeadless {
                    args,
                    env,
                    workspace,
                    timeout_secs,
                } => {
                    let rendered_args: Vec<String> = args
                        .iter()
                        .map(|a| isolated.render_template(a, &vars))
                        .collect();
                    let refs: Vec<&str> = rendered_args.iter().map(String::as_str).collect();
                    ensure_no_logout(recipe.credentials.forbid_logout, "RunHeadless", &refs)?;
                    let ws = isolated.resolve_workspace(workspace.as_deref())?;
                    let run_env = isolated.build_env(
                        recipe,
                        Some(scenario),
                        provider_bin,
                        rimz_bin,
                        shim_path.as_deref(),
                        scenario.requires_credentials,
                        env,
                    );
                    let output = run_command_with_timeout(
                        provider_bin,
                        &rendered_args,
                        &ws,
                        &run_env,
                        Duration::from_secs(*timeout_secs),
                    )?;
                    if !output.status.success() {
                        let stderr_tail = scrub_tail_lines(
                            tail_preview(&output.stderr, 8),
                            &isolated.extra_secrets,
                        );
                        let stdout_tail = scrub_tail_lines(
                            tail_preview(&output.stdout, 4),
                            &isolated.extra_secrets,
                        );
                        bail!(
                            "headless command `{}` {:?} failed ({}): stderr={stderr_tail:?} stdout={stdout_tail:?}",
                            provider_bin.display(),
                            rendered_args,
                            output.status
                        );
                    }
                }
                StepAction::SendText {
                    text,
                    submit,
                    delay_ms,
                    record_prompt,
                } => {
                    let rendered = isolated.render_template(text, &vars);
                    logout_guard.push_text("SendText", &rendered, *submit)?;
                    let session = tmux
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("SendText without running tmux session"))?;
                    last_seq = current_seq(raw_dir);
                    session.send_text(&rendered, *submit, *delay_ms)?;
                    if *record_prompt && !rendered.starts_with('/') {
                        prompts.push(rendered);
                    }
                }
                StepAction::SendKeys { keys } => {
                    logout_guard.push_keys("SendKeys", keys)?;
                    let session = tmux
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("SendKeys without running tmux session"))?;
                    last_seq = current_seq(raw_dir);
                    session.send_keys(keys)?;
                }
                StepAction::WaitHook {
                    event,
                    min_count,
                    after_last,
                    contains,
                    timeout_secs,
                } => {
                    let after = if *after_last { last_seq } else { 0 };
                    let seq = wait_for_hook(
                        raw_dir,
                        tmux.as_ref(),
                        event,
                        *min_count,
                        after,
                        contains.as_deref(),
                        Duration::from_secs(*timeout_secs),
                        &isolated.extra_secrets,
                    )?;
                    last_seq = seq;
                }
                StepAction::WaitStatusline {
                    contains,
                    after_last,
                    timeout_secs,
                } => {
                    let after = if *after_last { last_seq } else { 0 };
                    let seq = wait_for_statusline(
                        raw_dir,
                        after,
                        contains.as_deref(),
                        Duration::from_secs(*timeout_secs),
                    )?;
                    last_seq = seq;
                }
                StepAction::WaitPane {
                    contains,
                    timeout_secs,
                } => {
                    let session = tmux
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("WaitPane without running tmux session"))?;
                    wait_for_pane(
                        session,
                        contains,
                        Duration::from_secs(*timeout_secs),
                        &isolated.extra_secrets,
                    )?;
                }
                StepAction::WaitFile {
                    root,
                    glob: pattern,
                    timeout_secs,
                } => {
                    let base = isolated.root_path(*root);
                    wait_for_file(base, pattern, Duration::from_secs(*timeout_secs))?;
                }
                StepAction::WaitSqlite {
                    root,
                    path,
                    sql,
                    timeout_secs,
                } => {
                    let db_path = isolated.root_path(*root).join(path);
                    wait_for_sqlite(&db_path, sql, Duration::from_secs(*timeout_secs))?;
                }
                StepAction::WaitExit { timeout_secs } => {
                    if let Some(session) = tmux.as_ref() {
                        wait_for_exit(session, Duration::from_secs(*timeout_secs))?;
                    }
                }
                StepAction::Sleep { ms } => {
                    std::thread::sleep(Duration::from_millis(*ms));
                }
                StepAction::Snapshot { label } => {
                    let seq = record_manual_snapshot(&recorder_cfg, label, None)?;
                    last_seq = seq;
                }
                StepAction::CapturePane { label } => {
                    if let Some(session) = tmux.as_ref() {
                        let pane_dir = raw_dir.join("panes");
                        fs::create_dir_all(&pane_dir)?;
                        let text = session.capture_pane();
                        fs::write(pane_dir.join(format!("{label}.txt")), text)?;
                    }
                }
                StepAction::WriteFile {
                    root,
                    path,
                    content,
                    mode,
                } => {
                    let target = isolated.root_path(*root).join(path);
                    let rendered = isolated.render_template(content, &vars);
                    if let Some(mode) = mode {
                        write_file_with_mode(&target, rendered.as_bytes(), *mode)?;
                    } else {
                        if let Some(parent) = target.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        fs::write(&target, rendered)?;
                    }
                }
                StepAction::RemoveFile { root, path } => {
                    let target = isolated.root_path(*root).join(path);
                    if target.exists() {
                        let _ = fs::remove_file(&target);
                    }
                }
                StepAction::Kill { signal } => {
                    logout_guard.reset();
                    if let Some(mut active) = tmux.take() {
                        if signal.eq_ignore_ascii_case("SIGKILL")
                            || signal.eq_ignore_ascii_case("KILL")
                            || signal == "9"
                        {
                            active.force_stop();
                        } else {
                            active.kill_pane_process(signal);
                            active.stop();
                        }
                    }
                }
                StepAction::HttpProbe {
                    url,
                    org_header,
                    status_date_keys,
                    timeout_secs,
                } => {
                    probe_idx += 1;
                    run_http_probe(
                        &isolated,
                        recipe,
                        raw_dir,
                        probe_idx,
                        url,
                        org_header.as_deref(),
                        status_date_keys,
                        captured_date,
                        Duration::from_secs(*timeout_secs),
                    )?;
                }
                StepAction::SubprocessProbe {
                    program,
                    args,
                    timeout_secs,
                } => {
                    probe_idx += 1;
                    let prog_str = isolated.render_template(program, &vars);
                    let rendered_args: Vec<String> = args
                        .iter()
                        .map(|a| isolated.render_template(a, &vars))
                        .collect();
                    let mut check_refs = vec![prog_str.as_str()];
                    check_refs.extend(rendered_args.iter().map(String::as_str));
                    ensure_no_logout(
                        recipe.credentials.forbid_logout,
                        "SubprocessProbe",
                        &check_refs,
                    )?;
                    let env = isolated.build_env(
                        recipe,
                        Some(scenario),
                        provider_bin,
                        rimz_bin,
                        None,
                        scenario.requires_credentials,
                        &BTreeMap::new(),
                    );
                    let output = run_command_with_timeout(
                        Path::new(&prog_str),
                        &rendered_args,
                        &isolated.workspace,
                        &env,
                        Duration::from_secs(*timeout_secs),
                    )?;
                    let recorded_program = Path::new(&prog_str)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned)
                        .unwrap_or(prog_str);
                    let probes_dir = raw_dir.join("probes");
                    fs::create_dir_all(&probes_dir)?;
                    let probe = RawProbe {
                        transport: "subprocess".to_owned(),
                        url: None,
                        status: None,
                        body: None,
                        program: Some(recorded_program),
                        args: rendered_args,
                        exit_code: output.status.code(),
                        stdout: Some(String::from_utf8_lossy(&output.stdout).into_owned()),
                        stderr: Some(String::from_utf8_lossy(&output.stderr).into_owned()),
                    };
                    fs::write(
                        probes_dir.join(format!("probe-{probe_idx:04}.json")),
                        serde_json::to_string_pretty(&probe)?,
                    )?;
                }
                StepAction::StageRedactedAuth {
                    root,
                    path,
                    content,
                } => {
                    let tag = path_root_tag(*root);
                    let target = raw_dir.join("staged_files").join(tag).join(path);
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    let rendered = isolated.render_template(content, &vars);
                    fs::write(&target, rendered)?;
                }
                StepAction::SnapshotCredentialFreeDb { label } => {
                    let fresh = IsolatedHome::create(recipe, None, real_home)?;
                    let snap_result = (|| -> Result<u64> {
                        let db_rel =
                            recipe.credentials.db_rel_path.as_deref().ok_or_else(|| {
                                anyhow::anyhow!(
                                    "SnapshotCredentialFreeDb requires credentials.db_rel_path"
                                )
                            })?;
                        let env = fresh.build_env(
                            recipe,
                            None,
                            provider_bin,
                            rimz_bin,
                            None,
                            false,
                            &BTreeMap::new(),
                        );
                        let mut tpl = BTreeMap::new();
                        tpl.insert(
                            "provider_bin".to_owned(),
                            provider_bin.to_string_lossy().into_owned(),
                        );
                        for cmd_spec in &recipe.credentials.init_commands {
                            if cmd_spec.is_empty() {
                                continue;
                            }
                            let prog = fresh.render_template(&cmd_spec[0], &tpl);
                            let cargs: Vec<String> = cmd_spec[1..]
                                .iter()
                                .map(|a| fresh.render_template(a, &tpl))
                                .collect();
                            let _ = run_command_with_timeout(
                                Path::new(&prog),
                                &cargs,
                                &fresh.workspace,
                                &env,
                                Duration::from_secs(30),
                            )?;
                        }
                        let empty_db = fresh.root_path(recipe.credentials.dest_root).join(db_rel);
                        record_manual_snapshot(
                            &recorder_cfg,
                            label,
                            Some((recipe.credentials.dest_root, db_rel, &empty_db)),
                        )
                    })();
                    let teardown_result = fresh.teardown_and_verify(recipe);
                    teardown_result?;
                    last_seq = snap_result?;
                }
                StepAction::TruncateAfter => {
                    preserve_provider_files(&isolated, recipe, scenario, raw_dir)?;
                    preserve_seq = Some(current_seq(raw_dir));
                    preserve_probes = Some(probe_idx);
                    files_snapshotted_at_truncate = true;
                }
            }
        }

        if preserve_seq.is_none() {
            let seq = current_seq(raw_dir);
            if seq > 0 {
                preserve_seq = Some(seq);
            }
        }

        if !files_snapshotted_at_truncate {
            preserve_provider_files(&isolated, recipe, scenario, raw_dir)?;
        }
        let session_ids = collect_session_ids(raw_dir);
        let meta = RawMeta {
            scenario: scenario.slug.clone(),
            adapter: recipe.adapter.clone(),
            version: version.to_owned(),
            captured_date: captured_date.to_owned(),
            scratch_home: isolated.home.to_string_lossy().into_owned(),
            scratch_provider_home: isolated.provider_home.to_string_lossy().into_owned(),
            scratch_workspace: isolated.workspace.to_string_lossy().into_owned(),
            scratch_other_workspaces: isolated
                .other_workspaces
                .iter()
                .map(|(k, v)| (k.clone(), v.to_string_lossy().into_owned()))
                .collect(),
            preserve_seq,
            preserve_probes,
            files_snapshotted_at_truncate,
            prompts,
            session_ids,
        };
        fs::write(
            raw_dir.join("meta.json"),
            serde_json::to_string_pretty(&meta)?,
        )?;
        Ok(())
    })();

    if let Some(mut active) = tmux {
        active.stop();
    }
    let extra_secrets = isolated.extra_secrets.clone();
    let teardown_result = isolated.teardown_and_verify(recipe);

    teardown_result?;
    run_result.map(|()| extra_secrets)
}

#[expect(
    clippy::too_many_arguments,
    reason = "tmux scenario start passes recipe, scenario, binaries, shim, launch args, and template vars"
)]
fn start_tmux_for_scenario(
    isolated: &IsolatedHome,
    recipe: &Recipe,
    scenario: &ScenarioRecipe,
    provider_bin: &Path,
    rimz_bin: &Path,
    shim_path: Option<&Path>,
    step_args: &[String],
    step_env: &BTreeMap<String, String>,
    workspace_alias: Option<&str>,
    replace_default_args: bool,
    tpl_vars: &BTreeMap<String, String>,
) -> Result<TmuxSession> {
    let mut args = Vec::new();
    if !replace_default_args && !scenario.replace_default_args {
        args.extend(
            recipe
                .drive
                .default_args
                .iter()
                .map(|a| isolated.render_template(a, tpl_vars)),
        );
    }
    args.extend(
        scenario
            .extra_args
            .iter()
            .map(|a| isolated.render_template(a, tpl_vars)),
    );
    args.extend(step_args.iter().cloned());

    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    ensure_no_logout(recipe.credentials.forbid_logout, "tmux launch", &refs)?;

    let ws = isolated.resolve_workspace(workspace_alias)?;
    let mut plain_env = isolated.build_env(
        recipe,
        Some(scenario),
        provider_bin,
        rimz_bin,
        shim_path,
        false,
        step_env,
    );
    let empty_secrets = BTreeMap::new();
    let secret_env = if scenario.requires_credentials {
        for key in isolated.cred_env.keys() {
            plain_env.remove(key);
        }
        &isolated.cred_env
    } else {
        &empty_secrets
    };
    TmuxSession::start(
        isolated,
        &ws,
        recipe.drive.cols,
        recipe.drive.rows,
        recipe.drive.exit_hold_ms,
        &plain_env,
        secret_env,
        provider_bin,
        &args,
    )
}

fn wait_for_ready(
    tmux: &Option<TmuxSession>,
    raw_dir: &Path,
    recipe: &Recipe,
    after_seq: u64,
    use_hooks: bool,
    extra_secrets: &[String],
) -> Result<u64> {
    let timeout = Duration::from_secs(recipe.drive.ready_timeout_secs);
    let mut seq = after_seq;
    if use_hooks && let Some(hook) = recipe.drive.ready_hook.as_deref() {
        seq = wait_for_hook(
            raw_dir,
            tmux.as_ref(),
            hook,
            1,
            after_seq,
            None,
            timeout,
            extra_secrets,
        )?;
    } else if let Some(pane_text) = recipe.drive.ready_pane.as_deref()
        && let Some(session) = tmux.as_ref()
    {
        wait_for_pane(session, pane_text, timeout, extra_secrets)?;
    }
    if recipe.drive.ready_settle_ms > 0 {
        std::thread::sleep(Duration::from_millis(recipe.drive.ready_settle_ms));
    }
    Ok(seq)
}

fn scrub_tail_lines(lines: Vec<String>, extra_secrets: &[String]) -> Vec<String> {
    if lines.is_empty() {
        return lines;
    }
    let joined = lines.join("\n");
    scrub_diagnostic_text(&joined, extra_secrets)
        .split('\n')
        .map(str::to_owned)
        .collect()
}

fn tail_preview(bytes: &[u8], max_lines: usize) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .rev()
        .take(max_lines)
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

fn apply_scenario_config_overlays(
    isolated: &IsolatedHome,
    recipe: &Recipe,
    scenario: &ScenarioRecipe,
) -> Result<()> {
    let Some(rel_cfg) = recipe.isolation.config_path.as_deref() else {
        return Ok(());
    };
    let target = isolated
        .root_path(recipe.isolation.config_root)
        .join(rel_cfg);
    let empty = BTreeMap::new();

    if let Some(append) = scenario.config_append.as_deref() {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut existing = fs::read_to_string(&target).unwrap_or_default();
        if !existing.is_empty() && !existing.ends_with('\n') {
            existing.push('\n');
        }
        existing.push_str(&isolated.render_template(append, &empty));
        if !existing.ends_with('\n') {
            existing.push('\n');
        }
        fs::write(&target, existing)?;
    }

    if let Some(merge_toml) = &scenario.config_json_merge {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut base: Value = fs::read_to_string(&target)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| json!({}));
        let overlay = serde_json::to_value(merge_toml)?;
        let rendered_overlay = render_json_templates(&overlay, isolated);
        merge_json(&mut base, rendered_overlay);
        fs::write(&target, serde_json::to_string_pretty(&base)?)?;
    }
    Ok(())
}

fn render_json_templates(val: &Value, isolated: &IsolatedHome) -> Value {
    let empty = BTreeMap::new();
    match val {
        Value::String(s) => Value::String(isolated.render_template(s, &empty)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|i| render_json_templates(i, isolated))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                out.insert(
                    isolated.render_template(k, &empty),
                    render_json_templates(v, isolated),
                );
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn merge_json(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(overlay_map)) => {
            for (k, v) in overlay_map {
                merge_json(base_map.entry(k).or_insert(Value::Null), v);
            }
        }
        (slot, new_val) => *slot = new_val,
    }
}

fn read_raw_events(raw_dir: &Path) -> Vec<RawEvent> {
    let path = raw_dir.join("events.jsonl");
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str::<RawEvent>(trimmed).ok()
            }
        })
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "hook wait polls recorded frames with timeout, count, substring filter, and secret scrubbing"
)]
fn wait_for_hook(
    raw_dir: &Path,
    session: Option<&TmuxSession>,
    event: &str,
    min_count: usize,
    after_seq: u64,
    contains: Option<&str>,
    timeout: Duration,
    extra_secrets: &[String],
) -> Result<u64> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let events = read_raw_events(raw_dir);
        let mut matched_count = 0;
        let mut matched_seq = 0;
        for ev in &events {
            if ev.seq <= after_seq || ev.channel != "hook" {
                continue;
            }
            if ev.event.as_deref() != Some(event) {
                continue;
            }
            if let Some(needle) = contains {
                let text = serde_json::to_string(&ev.payload).unwrap_or_default();
                if !text.contains(needle) {
                    continue;
                }
            }
            matched_count += 1;
            matched_seq = ev.seq;
        }
        if matched_count >= min_count {
            return Ok(matched_seq);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let observed: Vec<String> = read_raw_events(raw_dir)
        .into_iter()
        .filter(|ev| ev.seq > after_seq && ev.channel == "hook")
        .map(|ev| {
            let name = ev.event.unwrap_or_else(|| "unknown".to_owned());
            let detail = ev
                .payload
                .get("notificationType")
                .or_else(|| ev.payload.get("reason"))
                .or_else(|| ev.payload.get("toolName"))
                .or_else(|| ev.payload.get("tool_name"))
                .and_then(Value::as_str);
            let entry = match detail {
                Some(d) => format!("{name}({d})"),
                None => name,
            };
            scrub_diagnostic_text(&entry, extra_secrets)
        })
        .collect();
    let pane_tail = scrub_tail_lines(
        session
            .map(|tmux| tail_preview(tmux.capture_pane().as_bytes(), 10))
            .unwrap_or_default(),
        extra_secrets,
    );
    bail!(
        "timed out after {}s waiting for hook `{event}` (min_count={min_count}, after_seq={after_seq}, observed_hooks=[{}], pane_tail={pane_tail:?})",
        timeout.as_secs(),
        observed.join(", ")
    )
}

fn wait_for_statusline(
    raw_dir: &Path,
    after_seq: u64,
    contains: Option<&str>,
    timeout: Duration,
) -> Result<u64> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let events = read_raw_events(raw_dir);
        for ev in events.iter().rev() {
            if ev.seq <= after_seq || ev.channel != "statusline" {
                continue;
            }
            if let Some(needle) = contains {
                let text = serde_json::to_string(&ev.payload).unwrap_or_default();
                if !text.contains(needle) {
                    continue;
                }
            }
            return Ok(ev.seq);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!(
        "timed out after {}s waiting for statusline (after_seq={after_seq})",
        timeout.as_secs()
    )
}

fn wait_for_pane(
    session: &TmuxSession,
    contains: &str,
    timeout: Duration,
    extra_secrets: &[String],
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let text = session.capture_pane();
        if text.contains(contains) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let pane_tail = scrub_tail_lines(
        tail_preview(session.capture_pane().as_bytes(), 5),
        extra_secrets,
    );
    bail!(
        "timed out after {}s waiting for pane text `{contains}` (pane_tail={pane_tail:?})",
        timeout.as_secs()
    )
}

fn wait_for_file(root: &Path, pattern: &str, timeout: Duration) -> Result<()> {
    let full = root.join(pattern);
    let full_str = full.to_string_lossy().into_owned();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(paths) = glob::glob(&full_str)
            && paths.flatten().any(|p| p.is_file())
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!(
        "timed out after {}s waiting for file matching `{pattern}`",
        timeout.as_secs()
    )
}

fn wait_for_sqlite(db_path: &Path, sql: &str, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if db_path.is_file()
            && let Ok(conn) = Connection::open_with_flags(
                db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            && let Ok(mut stmt) = conn.prepare(sql)
            && let Ok(mut rows) = stmt.query([])
            && let Ok(Some(row)) = rows.next()
        {
            let matched = row.get::<_, i64>(0).map(|n| n > 0).unwrap_or(true);
            if matched {
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    bail!(
        "timed out after {}s waiting for sqlite condition `{sql}` on `{}`",
        timeout.as_secs(),
        db_path.display()
    )
}

fn wait_for_exit(session: &TmuxSession, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !session.is_alive() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!(
        "timed out after {}s waiting for private tmux session to exit",
        timeout.as_secs()
    )
}

fn run_command_with_timeout(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<std::process::Output> {
    const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);

    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .with_context(|| format!("spawning `{}` {:?}", program.display(), args))?;

    let child_pid = child.id();
    let _pgid_guard = i32::try_from(child_pid)
        .ok()
        .filter(|&pid| pid > 0)
        .map(CleanupPgidGuard::new);
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    let kill_timed_out_tree = |child: &mut std::process::Child| {
        let tree = collect_descendant_pids(child_pid);
        if let Ok(raw_pid) = i32::try_from(child_pid)
            && let Some(pgid) = Pid::from_raw(raw_pid)
        {
            let _ = kill_process_group(pgid, Signal::KILL);
        }
        signal_collected_tree(&tree, "KILL");
        let _ = child.kill();
        let _ = child.wait();
    };
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            kill_timed_out_tree(&mut child);
            let drain_until = Instant::now() + PIPE_DRAIN_GRACE;
            while !(stdout_reader.is_finished() && stderr_reader.is_finished())
                && Instant::now() < drain_until
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            bail!(
                "command `{}` {:?} timed out after {}s",
                program.display(),
                args,
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    };

    while !(stdout_reader.is_finished() && stderr_reader.is_finished()) {
        if start.elapsed() >= timeout {
            kill_timed_out_tree(&mut child);
            let drain_until = Instant::now() + PIPE_DRAIN_GRACE;
            while !(stdout_reader.is_finished() && stderr_reader.is_finished())
                && Instant::now() < drain_until
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            bail!(
                "command `{}` {:?} timed out waiting for output pipes after {}s",
                program.display(),
                args,
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "HTTP probe records status/body with optional org header and date key overrides"
)]
fn run_http_probe(
    isolated: &IsolatedHome,
    recipe: &Recipe,
    raw_dir: &Path,
    probe_idx: usize,
    url: &str,
    org_header: Option<&str>,
    status_date_keys: &[String],
    captured_date: &str,
    timeout: Duration,
) -> Result<()> {
    let (token, org_id) = read_oauth_bearer_from_scratch(isolated, recipe)?;
    let agent = ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .timeout_global(Some(timeout))
            .max_redirects(0)
            .http_status_as_error(false)
            .build(),
    );

    let mut req = agent
        .get(url)
        .header("Authorization", &format!("Bearer {token}"));
    if let (Some(header), Some(org)) = (org_header, org_id.as_deref()) {
        req = req.header(header, org);
    }

    let mut resp = req
        .call()
        .with_context(|| format!("HTTP probe GET `{url}`"))?;
    let status = resp.status().as_u16();
    let mut body = resp.body_mut().read_to_string().unwrap_or_default();

    if !status_date_keys.is_empty()
        && let Ok(mut parsed) = serde_json::from_str::<Value>(&body)
    {
        rewrite_json_date_keys(
            &mut parsed,
            status_date_keys,
            &format!("{captured_date}T00:00:00Z"),
        );
        if let Ok(rendered) = serde_json::to_string(&parsed) {
            body = rendered;
        }
    }

    let probes_dir = raw_dir.join("probes");
    fs::create_dir_all(&probes_dir)?;
    let probe = RawProbe {
        transport: "http".to_owned(),
        url: Some(url.to_owned()),
        status: Some(status),
        body: Some(body),
        program: None,
        args: Vec::new(),
        exit_code: None,
        stdout: None,
        stderr: None,
    };
    fs::write(
        probes_dir.join(format!("probe-{probe_idx:04}.json")),
        serde_json::to_string_pretty(&probe)?,
    )?;
    Ok(())
}

fn read_oauth_bearer_from_scratch(
    isolated: &IsolatedHome,
    recipe: &Recipe,
) -> Result<(String, Option<String>)> {
    if recipe.adapter != "opencode" {
        bail!(
            "OAuth SQLite probe is only supported for adapter `opencode`, got `{}`",
            recipe.adapter
        );
    }
    let db_rel =
        recipe.credentials.db_rel_path.as_deref().ok_or_else(|| {
            anyhow::anyhow!("OpenCode OAuth probe requires credentials.db_rel_path")
        })?;
    let db_path = isolated
        .root_path(recipe.credentials.dest_root)
        .join(db_rel);
    if !db_path.is_file() {
        bail!(
            "OpenCode OAuth probe requires scratch credential database `{}`",
            db_path.display()
        );
    }
    let table = recipe.credentials.table.as_deref().unwrap_or("credential");
    if !table
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        bail!("invalid SQLite table identifier `{table}`");
    }
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let sql = format!(
        "SELECT value FROM \"{table}\" WHERE integration_id = 'opencode' ORDER BY active DESC, time_created DESC, id DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let Ok(raw) = row.get::<_, String>(0) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let kind = val.get("type").and_then(Value::as_str);
        if kind != Some("oauth") {
            bail!(
                "selected OpenCode credential row has type {:?}, expected \"oauth\" for Go quota probe",
                kind
            );
        }
        let token = val
            .get("access")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "selected OpenCode OAuth credential row has no non-empty `access` token"
                )
            })?;
        let expires = val.get("expires").and_then(Value::as_i64).ok_or_else(|| {
            anyhow::anyhow!(
                "selected OpenCode OAuth credential row has no integer `expires` timestamp"
            )
        })?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        if expires <= now_ms {
            bail!(
                "selected OpenCode OAuth credential token is expired (expires={expires} <= now_ms={now_ms})"
            );
        }
        let org_id = val
            .get("metadata")
            .and_then(|meta| meta.get("orgID"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        return Ok((token, org_id));
    }
    bail!(
        "no OpenCode OAuth credential row (`integration_id = 'opencode'`, `type = 'oauth'`) found in scratch database `{}`",
        db_path.display()
    )
}

fn rewrite_json_date_keys(val: &mut Value, keys: &[String], replacement: &str) {
    match val {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if keys.iter().any(|target| target == k) && v.is_string() {
                    *v = Value::String(replacement.to_owned());
                } else {
                    rewrite_json_date_keys(v, keys, replacement);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_json_date_keys(item, keys, replacement);
            }
        }
        _ => {}
    }
}

fn latest_session_id(raw_dir: &Path, isolated: &IsolatedHome, recipe: &Recipe) -> Option<String> {
    let events = read_raw_events(raw_dir);
    for ev in events.iter().rev() {
        for key in ["session_id", "sessionId", "conversationId"] {
            if let Some(sid) = ev
                .payload
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(sid.to_owned());
            }
        }
    }
    for spec in &recipe.builder.sqlite_files {
        let db = isolated.root_path(spec.root).join(&spec.path);
        if db.is_file()
            && let Ok(conn) = Connection::open_with_flags(
                &db,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            && let Ok(mut stmt) =
                conn.prepare("SELECT id FROM session_v2 ORDER BY rowid DESC LIMIT 1")
            && let Ok(mut rows) = stmt.query([])
            && let Ok(Some(row)) = rows.next()
            && let Ok(id) = row.get::<_, String>(0)
        {
            return Some(id);
        }
    }
    None
}

fn collect_session_ids(raw_dir: &Path) -> Vec<String> {
    let mut ids = Vec::new();
    for ev in read_raw_events(raw_dir) {
        for key in ["session_id", "sessionId", "conversationId"] {
            if let Some(sid) = ev
                .payload
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                && !ids.iter().any(|existing| existing == sid)
            {
                ids.push(sid.to_owned());
            }
        }
    }
    ids
}

fn preserve_provider_files(
    isolated: &IsolatedHome,
    recipe: &Recipe,
    scenario: &ScenarioRecipe,
    raw_dir: &Path,
) -> Result<()> {
    let files_root = raw_dir.join("files");

    for pattern in &recipe.builder.transcript_globs {
        copy_glob_matches(
            &isolated.provider_home,
            pattern,
            &files_root.join("provider_home"),
            |rel| {
                scenario.keep_credential || !is_credential_file(recipe, PathRoot::ProviderHome, rel)
            },
        )?;
    }

    for pattern in &recipe.builder.file_globs {
        for root in [PathRoot::ProviderHome, PathRoot::Home, PathRoot::Workspace] {
            let src_root = isolated.root_path(root);
            let dst_root = files_root.join(path_root_tag(root));
            copy_glob_matches(src_root, pattern, &dst_root, |rel| {
                scenario.keep_credential || !is_credential_file(recipe, root, rel)
            })?;
        }
    }

    for spec in &recipe.builder.sqlite_files {
        let src_db = isolated.root_path(spec.root).join(&spec.path);
        if src_db.is_file() {
            let dst_db = files_root.join(path_root_tag(spec.root)).join(&spec.path);
            let _ = backup_sqlite_file(&src_db, &dst_db);
        }
    }

    Ok(())
}

fn copy_glob_matches<F>(src_root: &Path, pattern: &str, dst_root: &Path, allow_rel: F) -> Result<()>
where
    F: Fn(&str) -> bool,
{
    let full = src_root.join(pattern);
    let Ok(paths) = glob::glob(&full.to_string_lossy()) else {
        return Ok(());
    };
    for entry in paths.flatten() {
        if !entry.is_file() {
            continue;
        }
        let Ok(rel) = entry.strip_prefix(src_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !allow_rel(&rel_str) {
            continue;
        }
        let dst = dst_root.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::copy(&entry, &dst);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
