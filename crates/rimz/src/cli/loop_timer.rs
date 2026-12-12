//! Opt-in operating-system timer for loop roots without an open room.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use jiff::{Timestamp, ZonedDateTime};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use rimz::disk::atomic::write_bytes_atomically;
use rimz::disk::paths::RuntimePaths;
use rimz::harness::schedule::catalog::TaskCatalog;
use rimz::harness::schedule::fire::LoopRunHost;
use rimz::harness::schedule::timer_units::{
    LAUNCHD_LABEL, SYSTEMD_TIMER, launchd_path, systemd_paths,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TimerBackend {
    Systemd,
    Launchd,
}

impl TimerBackend {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Systemd => "systemd user",
            Self::Launchd => "launchd agent",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TimerStatus {
    Installed {
        backend: TimerBackend,
        exec: PathBuf,
        active: bool,
    },
    NotInstalled,
}

impl TimerStatus {
    pub(super) const fn active(&self) -> bool {
        matches!(self, Self::Installed { active: true, .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TimerReport {
    pub(super) backend: TimerBackend,
    pub(super) path: PathBuf,
    pub(super) changed: bool,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum TimerErr {
    #[error(
        "loop timer under systemd requires `systemd-run`; install systemd-run and make it available on the timer's PATH"
    )]
    MissingSystemdRun,
    #[error(
        "loop tick under systemd cannot reach the systemd user manager that `systemd-run --user` needs: {detail}; run the tick from the user's own systemd instance, which `rimz loop timer install` sets up, or give the calling unit a live user session (a running `systemd --user` and its XDG_RUNTIME_DIR)"
    )]
    UnreachableUserManager { detail: String },
    #[error("cannot resolve the RimZ executable: {0}")]
    CurrentExe(#[source] std::io::Error),
    #[error("cannot prepare loop timer file {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: rimz::disk::atomic::AtomicErr,
    },
    #[error("cannot remove loop timer file {path}: {source}")]
    Remove {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot run `{program}`: {source}")]
    Spawn {
        program: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("`{program} {args}` failed: {detail}")]
    Command {
        program: &'static str,
        args: String,
        detail: String,
    },
    #[error(
        "this platform has no managed loop timer backend; add this crontab entry instead:\n{hint}"
    )]
    Unsupported { hint: String },
}

type Result<T> = std::result::Result<T, TimerErr>;

const PROJECT_TASK_FAILURE_MARKER: &str = "loop-project-task-failures.toml";

#[derive(Debug, Serialize, Deserialize)]
struct ProjectTaskFailureMarker {
    reported_hash: String,
    reported_at: Timestamp,
}

pub(super) fn tick(now: &ZonedDateTime) -> Result<()> {
    let host = detect_host(
        std::env::var_os("INVOCATION_ID").is_some(),
        which::which("systemd-run").is_ok(),
        user_manager_reachable,
    )?;
    let active_roots = task_roots();
    let granted_roots: BTreeSet<PathBuf> = match rimz::trust::granted_roots() {
        Ok(roots) => roots.into_iter().collect(),
        Err(err) => {
            tracing::warn!(error = %err, "loop tick could not enumerate trusted project roots");
            BTreeSet::new()
        }
    };
    for root in active_roots.union(&granted_roots) {
        let state = match rimz::StatePaths::for_project_root(root) {
            Ok(state) => state,
            Err(err) => {
                tracing::warn!(root = %root.display(), error = %err, "loop tick could not resolve state paths");
                continue;
            }
        };
        let (runtime, existing_room) = match super::open_existing_store_at(state.clone()) {
            Ok(Some(store)) => (store.runtime_paths().clone(), true),
            Ok(None) => {
                let runtime = match rimz::RuntimePaths::for_state(&state) {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        tracing::warn!(root = %root.display(), error = %err, "loop tick could not resolve runtime paths");
                        continue;
                    }
                };
                (runtime, false)
            }
            Err(err) => {
                tracing::warn!(root = %root.display(), error = %err, "loop tick could not resolve runtime paths");
                continue;
            }
        };
        if runtime_is_open(&runtime) {
            continue;
        }
        if granted_roots.contains(root) {
            report_project_task_failures(root, &state);
        }
        if !active_roots.contains(root) {
            continue;
        }
        let prepared = if existing_room {
            runtime.ensure_dirs()
        } else {
            runtime.ensure_runtime_dirs()
        };
        if let Err(err) = prepared {
            tracing::warn!(root = %root.display(), error = %err, "loop tick could not prepare runtime paths");
            continue;
        }
        rimz::harness::schedule::fire::fire_due_tasks(&runtime, Some(root), now, host, None);
    }
    Ok(())
}

fn report_project_task_failures(root: &Path, state: &rimz::StatePaths) {
    let marker_path = state.cache_dir.join(PROJECT_TASK_FAILURE_MARKER);
    let failures =
        rimz::config::effective::project_task_failures(root, &rimz::disk::paths::rimz_home());
    if failures.load_error.is_none() && failures.refused_rows.is_empty() {
        clear_project_task_failure_marker(&marker_path);
        return;
    }
    let hash = project_task_failure_hash(failures.load_error.as_deref(), &failures.refused_rows);
    if read_project_task_failure_marker(&marker_path)
        .is_some_and(|marker| marker.reported_hash == hash)
    {
        return;
    }
    let session_name = rimz::workspace::record::read(&state.workspace_record)
        .ok()
        .map(|record| record.session_name)
        .or_else(|| {
            rimz::WorkspaceResolver::resolve(root, Some(root.to_path_buf()))
                .ok()
                .map(|workspace| workspace.session_name)
        })
        .unwrap_or_default();
    let sink = rimz::diag::DiagSink::under(
        state.root.clone(),
        state.workspace_id.clone(),
        &session_name,
        None,
    );
    sink.emit(rimz::diag::record::DiagEvent::LoopProjectTasksFailed {
        project_root: root.to_path_buf(),
        load_error: failures.load_error,
        refused_rows: failures.refused_rows,
    });
    let marker = ProjectTaskFailureMarker {
        reported_hash: hash,
        reported_at: Timestamp::now(),
    };
    match toml::to_string_pretty(&marker) {
        Ok(text) => {
            if let Err(err) = write_bytes_atomically(&marker_path, text.as_bytes()) {
                tracing::warn!(
                    path = %marker_path.display(),
                    error = %err,
                    "loop tick could not write project task failure marker"
                );
            }
        }
        Err(err) => {
            tracing::warn!(
                path = %marker_path.display(),
                error = %err,
                "loop tick could not serialize project task failure marker"
            );
        }
    }
}

fn project_task_failure_hash(
    load_error: Option<&str>,
    refused_rows: &BTreeMap<String, String>,
) -> String {
    let payload = serde_json::json!({
        "load_error": load_error,
        "refused_rows": refused_rows,
    });
    format!(
        "sha256:{}",
        hex::encode(Sha256::digest(payload.to_string().as_bytes()))
    )
}

fn read_project_task_failure_marker(path: &Path) -> Option<ProjectTaskFailureMarker> {
    match std::fs::read_to_string(path) {
        Ok(text) => match toml::from_str::<ProjectTaskFailureMarker>(&text) {
            Ok(marker) => Some(marker),
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "loop tick could not parse project task failure marker"
                );
                None
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "loop tick could not read project task failure marker"
            );
            None
        }
    }
}

fn clear_project_task_failure_marker(path: &Path) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "loop tick could not clear project task failure marker"
        );
    }
}

fn detect_host(
    under_systemd: bool,
    has_systemd_run: bool,
    user_manager: impl FnOnce() -> std::result::Result<(), String>,
) -> Result<LoopRunHost> {
    match (under_systemd, has_systemd_run) {
        (true, true) => match user_manager() {
            Ok(()) => Ok(LoopRunHost::TransientScope),
            Err(detail) => Err(TimerErr::UnreachableUserManager { detail }),
        },
        (true, false) => Err(TimerErr::MissingSystemdRun),
        (false, _) => Ok(LoopRunHost::IsolatedProcessGroup),
    }
}

/// Ask systemd whether the user manager is reachable, rather than deriving it
/// from the environment: `systemctl --user` acquires its bus through the same
/// call as `systemd-run --user --scope`, so the probe tracks systemd's own
/// fallback rules, which changed at v257. It runs only where its answer decides
/// the host, so a tick outside systemd spawns nothing.
fn user_manager_reachable() -> std::result::Result<(), String> {
    command_success("systemctl", &["--user", "show-environment"]).map_err(|err| err.to_string())
}

pub(super) fn uncovered_task_roots() -> usize {
    task_roots()
        .into_iter()
        .filter(|root| {
            RuntimePaths::for_project_root(root)
                .ok()
                .is_none_or(|runtime| !runtime_is_open(&runtime))
        })
        .count()
}

fn task_roots() -> BTreeSet<PathBuf> {
    let mut roots = TaskCatalog::load_lenient(None)
        .visible()
        .values()
        .map(|task| task.entry().resolved_root())
        .collect::<BTreeSet<_>>();
    roots.extend(rimz::harness::schedule::catalog::workspace_instance_roots());
    roots.extend(rimz::harness::schedule::run_log::open_fire_roots());
    match workflow_roots() {
        Ok(workflow) => roots.extend(workflow),
        Err(error) => tracing::warn!(%error, "loop tick could not enumerate workflow roots"),
    }
    match rimz::trust::granted_roots() {
        Ok(granted) => roots.extend(granted.into_iter().filter(|root| {
            TaskCatalog::load_lenient(Some(root))
                .visible()
                .values()
                .any(|task| {
                    matches!(
                        task.source(),
                        rimz::harness::schedule::catalog::TaskSource::Project { .. }
                    ) && task.entry().resolved_root() == root.as_path()
                })
        })),
        Err(err) => {
            tracing::warn!(error = %err, "loop tick could not enumerate trusted project roots")
        }
    }
    roots
}

/// The roots whose workflow runs need a tick: the room of a run that has not ended or that owes
/// its report or a stop. A room that cannot be read is skipped.
fn workflow_roots() -> std::result::Result<BTreeSet<PathBuf>, rimz::disk::paths::PathErr> {
    let mut roots = BTreeSet::new();
    for state in rimz::disk::paths::recorded_rooms_under(&rimz::disk::paths::rimz_home())? {
        let Ok(runs) = rimz::store::workflow_run::list(&state) else {
            continue;
        };
        if runs
            .iter()
            .any(rimz::store::workflow_run::Record::needs_tick)
            && let Ok(workspace) = rimz::workspace::record::read(&state.workspace_record)
        {
            roots.insert(workspace.project_root);
        }
    }
    Ok(roots)
}

fn runtime_is_open(runtime: &RuntimePaths) -> bool {
    rimz::sidebar::fresh_sidebar_present(runtime)
}

fn detect() -> Result<TimerBackend> {
    let exe = current_exe()?;
    detect_for(
        std::env::consts::OS,
        |program| which::which(program).is_ok(),
        &exe,
    )
}

pub(super) fn install() -> Result<TimerReport> {
    let backend = detect()?;
    let exec = current_exe()?;
    match backend {
        TimerBackend::Systemd => install_systemd(&exec),
        TimerBackend::Launchd => install_launchd(&exec),
    }
}

pub(super) fn status() -> Result<TimerStatus> {
    match native_backend() {
        TimerBackend::Systemd => systemd_status(),
        TimerBackend::Launchd => launchd_status(),
    }
}

fn systemd_status() -> Result<TimerStatus> {
    let systemd = systemd_paths();
    if !systemd.timer.exists() && !systemd.service.exists() {
        return Ok(TimerStatus::NotInstalled);
    }
    let active = command_output("systemctl", &["--user", "is-active", SYSTEMD_TIMER])
        .map(|output| output.status.success())
        .unwrap_or(false);
    Ok(TimerStatus::Installed {
        backend: TimerBackend::Systemd,
        exec: installed_exec(&systemd.service).unwrap_or_else(current_exe_lossy),
        active,
    })
}

fn launchd_status() -> Result<TimerStatus> {
    let plist = launchd_path();
    if !plist.exists() {
        return Ok(TimerStatus::NotInstalled);
    }
    let target = launchd_target();
    let active = command_output("launchctl", &["print", &target])
        .map(|output| output.status.success())
        .unwrap_or(false);
    Ok(TimerStatus::Installed {
        backend: TimerBackend::Launchd,
        exec: installed_exec(&plist).unwrap_or_else(current_exe_lossy),
        active,
    })
}

pub(super) fn remove() -> Result<TimerReport> {
    match native_backend() {
        TimerBackend::Systemd => remove_systemd(),
        TimerBackend::Launchd => remove_launchd(),
    }
}

fn remove_systemd() -> Result<TimerReport> {
    let systemd = systemd_paths();
    if systemd.timer.exists() || systemd.service.exists() {
        command_success("systemctl", &["--user", "disable", "--now", SYSTEMD_TIMER])?;
        remove_file_if_present(&systemd.timer)?;
        remove_file_if_present(&systemd.service)?;
        command_success("systemctl", &["--user", "daemon-reload"])?;
        return Ok(TimerReport {
            backend: TimerBackend::Systemd,
            path: systemd.timer,
            changed: true,
        });
    }

    Ok(TimerReport {
        backend: TimerBackend::Systemd,
        path: systemd.timer,
        changed: false,
    })
}

fn remove_launchd() -> Result<TimerReport> {
    let plist = launchd_path();
    if plist.exists() {
        let target = launchd_target();
        launchctl_bootout(&target)?;
        remove_file_if_present(&plist)?;
        return Ok(TimerReport {
            backend: TimerBackend::Launchd,
            path: plist,
            changed: true,
        });
    }

    Ok(TimerReport {
        backend: TimerBackend::Launchd,
        path: plist,
        changed: false,
    })
}

fn install_systemd(exec: &Path) -> Result<TimerReport> {
    let paths = systemd_paths();
    write_timer_file(&paths.service, render_systemd_service(exec).as_bytes())?;
    write_timer_file(&paths.timer, render_systemd_timer().as_bytes())?;
    command_success("systemctl", &["--user", "daemon-reload"])?;
    command_success("systemctl", &["--user", "enable", "--now", SYSTEMD_TIMER])?;
    Ok(TimerReport {
        backend: TimerBackend::Systemd,
        path: paths.timer,
        changed: true,
    })
}

fn install_launchd(exec: &Path) -> Result<TimerReport> {
    let plist = launchd_path();
    write_timer_file(&plist, render_launchd_plist(exec).as_bytes())?;
    let target = launchd_target();
    let path = plist.to_string_lossy();
    launchctl_bootout(&target)?;
    command_success("launchctl", &["bootstrap", &launchd_domain(), &path])?;
    Ok(TimerReport {
        backend: TimerBackend::Launchd,
        path: plist,
        changed: true,
    })
}

fn detect_for(os: &str, command_exists: impl Fn(&str) -> bool, exe: &Path) -> Result<TimerBackend> {
    if os == "linux" && command_exists("systemctl") {
        if !command_exists("systemd-run") {
            return Err(TimerErr::MissingSystemdRun);
        }
        return Ok(TimerBackend::Systemd);
    }
    if os == "macos" {
        return Ok(TimerBackend::Launchd);
    }
    Err(TimerErr::Unsupported {
        hint: format!("* * * * * {} loop tick", shell_quote(exe)),
    })
}

fn native_backend() -> TimerBackend {
    if cfg!(target_os = "macos") {
        TimerBackend::Launchd
    } else {
        TimerBackend::Systemd
    }
}

fn current_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(TimerErr::CurrentExe)?;
    Ok(exe.canonicalize().unwrap_or(exe))
}

fn current_exe_lossy() -> PathBuf {
    current_exe().unwrap_or_else(|_| PathBuf::from("rimz"))
}

fn launchd_domain() -> String {
    #[cfg(unix)]
    {
        format!("gui/{}", nix::unistd::Uid::current().as_raw())
    }
    #[cfg(not(unix))]
    {
        "gui/0".to_owned()
    }
}

fn launchd_target() -> String {
    format!("{}/{LAUNCHD_LABEL}", launchd_domain())
}

fn write_timer_file(path: &Path, bytes: &[u8]) -> Result<()> {
    write_bytes_atomically(path, bytes).map_err(|source| TimerErr::Write {
        path: path.to_path_buf(),
        source,
    })
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(TimerErr::Remove {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn command_output(program: &'static str, args: &[&str]) -> Result<Output> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|source| TimerErr::Spawn { program, source })
}

fn command_success(program: &'static str, args: &[&str]) -> Result<()> {
    let output = command_output(program, args)?;
    if output.status.success() {
        return Ok(());
    }
    Err(command_error(program, args, &output))
}

fn launchctl_bootout(target: &str) -> Result<()> {
    let args = ["bootout", target];
    let output = command_output("launchctl", &args)?;
    if output.status.success() || launchctl_service_absent(&output.stderr) {
        return Ok(());
    }
    Err(command_error("launchctl", &args, &output))
}

fn launchctl_service_absent(stderr: &[u8]) -> bool {
    let detail = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    detail.contains("no such process")
        || detail.contains("could not find")
        || detail.contains("not found")
}

fn command_error(program: &'static str, args: &[&str], output: &Output) -> TimerErr {
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    TimerErr::Command {
        program,
        args: args.join(" "),
        detail: if detail.is_empty() {
            output.status.to_string()
        } else {
            detail
        },
    }
}

fn render_systemd_service(exec: &Path) -> String {
    format!(
        "[Unit]\nDescription=Run due RimZ loop tasks\n\n[Service]\nType=oneshot\nExecStart={} loop tick\n",
        systemd_quote(exec)
    )
}

fn render_systemd_timer() -> &'static str {
    "[Unit]\nDescription=Check RimZ loop tasks every minute\n\n[Timer]\nOnBootSec=1min\nOnUnitActiveSec=1min\nAccuracySec=1s\nPersistent=false\n\n[Install]\nWantedBy=timers.target\n"
}

fn render_launchd_plist(exec: &Path) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>{LAUNCHD_LABEL}</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>{}</string>\n    <string>loop</string>\n    <string>tick</string>\n  </array>\n  <key>StartInterval</key>\n  <integer>60</integer>\n  <key>RunAtLoad</key>\n  <false/>\n</dict>\n</plist>\n",
        xml_escape(exec.to_string_lossy().as_ref())
    )
}

fn systemd_quote(path: &Path) -> String {
    let escaped = path
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

fn shell_quote(path: &Path) -> String {
    let raw = path.to_string_lossy();
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn installed_exec(path: &Path) -> Option<PathBuf> {
    let contents = std::fs::read_to_string(path).ok()?;
    if let Some(line) = contents.lines().find(|line| line.starts_with("ExecStart=")) {
        let value = line.strip_prefix("ExecStart=\"")?;
        let value = value.split("\" ").next()?;
        return Some(PathBuf::from(
            value
                .replace("%%", "%")
                .replace("\\\"", "\"")
                .replace("\\\\", "\\"),
        ));
    }
    let arguments = contents.split("<key>ProgramArguments</key>").nth(1)?;
    let value = arguments
        .split("<string>")
        .nth(1)?
        .split("</string>")
        .next()?;
    Some(PathBuf::from(
        value
            .replace("&apos;", "'")
            .replace("&quot;", "\"")
            .replace("&gt;", ">")
            .replace("&lt;", "<")
            .replace("&amp;", "&"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unprobed() -> std::result::Result<(), String> {
        panic!("a tick that cannot take the scope path needs no user-manager probe")
    }

    #[test]
    fn tick_host_requires_scope_support_under_systemd() {
        assert_eq!(
            detect_host(false, false, unprobed).unwrap(),
            LoopRunHost::IsolatedProcessGroup
        );
        assert_eq!(
            detect_host(false, true, unprobed).unwrap(),
            LoopRunHost::IsolatedProcessGroup
        );
        assert_eq!(
            detect_host(true, true, || Ok(())).unwrap(),
            LoopRunHost::TransientScope
        );
        assert!(matches!(
            detect_host(true, false, unprobed),
            Err(TimerErr::MissingSystemdRun)
        ));
        assert!(
            detect_host(true, false, unprobed)
                .unwrap_err()
                .to_string()
                .contains("install systemd-run")
        );
    }

    #[test]
    fn tick_refuses_when_the_user_manager_is_unreachable() {
        let err = detect_host(true, true, || {
            Err("Failed to connect to bus: No such file or directory".to_owned())
        })
        .expect_err("an unreachable user manager refuses the tick");
        assert!(matches!(err, TimerErr::UnreachableUserManager { .. }));
        let message = err.to_string();
        assert!(message.contains("Failed to connect to bus"));
        assert!(message.contains("rimz loop timer install"));
        assert!(message.contains("XDG_RUNTIME_DIR"));
    }

    #[test]
    fn timer_install_requires_systemd_run_only_for_systemd() {
        let exe = Path::new("/opt/rimz");
        let err = detect_for("linux", |program| program == "systemctl", exe).unwrap_err();
        assert!(matches!(err, TimerErr::MissingSystemdRun));
        assert!(err.to_string().contains("install systemd-run"));
        assert_eq!(
            detect_for("linux", |_| true, exe).unwrap(),
            TimerBackend::Systemd
        );
        assert_eq!(
            detect_for("macos", |_| panic!("launchd needs no systemd probe"), exe).unwrap(),
            TimerBackend::Launchd
        );
        assert!(matches!(
            detect_for("linux", |_| false, exe),
            Err(TimerErr::Unsupported { .. })
        ));
    }

    #[test]
    fn renders_systemd_units_with_an_escaped_exec_path() {
        let exec = Path::new("/opt/RimZ % build/rimz");
        assert_eq!(
            render_systemd_service(exec),
            "[Unit]\nDescription=Run due RimZ loop tasks\n\n[Service]\nType=oneshot\nExecStart=\"/opt/RimZ %% build/rimz\" loop tick\n"
        );
        assert!(render_systemd_timer().contains("OnUnitActiveSec=1min"));
        assert!(render_systemd_timer().contains("AccuracySec=1s"));
        assert!(render_systemd_timer().contains("Persistent=false"));
    }

    #[test]
    fn renders_launchd_plist_without_shell_interpolation() {
        let rendered = render_launchd_plist(Path::new("/Users/a & b/rimz"));
        assert!(rendered.contains("<string>/Users/a &amp; b/rimz</string>"));
        assert!(rendered.contains("<integer>60</integer>"));
        assert!(rendered.contains("<false/>"));
    }

    #[test]
    fn unsupported_platform_returns_a_crontab_hint() {
        let err = detect_for("freebsd", |_| false, Path::new("/opt/rimz bin/rimz"))
            .expect_err("unsupported");
        assert!(
            err.to_string()
                .contains("* * * * * '/opt/rimz bin/rimz' loop tick")
        );
    }

    #[test]
    fn launchd_bootout_ignores_only_absent_services() {
        assert!(launchctl_service_absent(
            b"Boot-out failed: 3: No such process"
        ));
        assert!(!launchctl_service_absent(
            b"Boot-out failed: 5: Input/output error"
        ));
    }
}
