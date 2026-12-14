use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::Value;
use serde_saphyr::{DuplicateKeyPolicy, NonFiniteFloatPolicy, Options};
use sha2::{Digest, Sha256};
use signal_hook::SigId;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use tempfile::TempDir;

use super::recipe::{
    CredentialMode, HookRouteKind, PathRoot, Recipe, ScenarioRecipe, ScratchRootKind,
};

#[derive(Default)]
struct CleanupRegistry {
    dirs: BTreeSet<PathBuf>,
    tmux_servers: BTreeSet<(PathBuf, String)>,
    child_pgids: BTreeSet<i32>,
}

fn cleanup_registry() -> &'static Mutex<CleanupRegistry> {
    static REGISTRY: OnceLock<Mutex<CleanupRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(CleanupRegistry::default()))
}

pub(crate) fn register_cleanup_dir(path: &Path) {
    cleanup_registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .dirs
        .insert(path.to_path_buf());
}

pub(crate) fn unregister_cleanup_dir(path: &Path) {
    cleanup_registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .dirs
        .remove(path);
}

pub(crate) fn register_cleanup_tmux(tmux_tmpdir: &Path, socket: &str) {
    cleanup_registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .tmux_servers
        .insert((tmux_tmpdir.to_path_buf(), socket.to_owned()));
}

pub(crate) fn unregister_cleanup_tmux(tmux_tmpdir: &Path, socket: &str) {
    cleanup_registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .tmux_servers
        .remove(&(tmux_tmpdir.to_path_buf(), socket.to_owned()));
}

pub(crate) fn register_cleanup_pgid(pgid: i32) {
    if pgid > 0 {
        cleanup_registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .child_pgids
            .insert(pgid);
    }
}

pub(crate) fn unregister_cleanup_pgid(pgid: i32) {
    cleanup_registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .child_pgids
        .remove(&pgid);
}

pub(crate) struct CleanupPgidGuard {
    pgid: i32,
}

impl CleanupPgidGuard {
    pub(crate) fn new(pgid: i32) -> Self {
        register_cleanup_pgid(pgid);
        Self { pgid }
    }
}

impl Drop for CleanupPgidGuard {
    fn drop(&mut self) {
        unregister_cleanup_pgid(self.pgid);
    }
}

pub(crate) fn run_registered_cleanup() {
    let (child_pgids, tmux_servers, dirs) = {
        let mut guard = cleanup_registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let pgids = std::mem::take(&mut guard.child_pgids);
        let tmux = std::mem::take(&mut guard.tmux_servers);
        let dirs = std::mem::take(&mut guard.dirs);
        (pgids, tmux, dirs)
    };
    for raw_pgid in child_pgids {
        if let Some(pgid) = Pid::from_raw(raw_pgid) {
            let _ = kill_process_group(pgid, Signal::KILL);
        }
    }
    for (tmux_tmpdir, socket) in tmux_servers {
        let _ = Command::new("tmux")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env("TMUX_TMPDIR", &tmux_tmpdir)
            .args(["-L", &socket, "-f", "/dev/null", "kill-server"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    for dir in dirs {
        let _ = fs::remove_dir_all(&dir);
    }
}

pub(crate) struct CleanupDirGuard {
    path: PathBuf,
}

impl CleanupDirGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        register_cleanup_dir(&path);
        Self { path }
    }
}

impl Drop for CleanupDirGuard {
    fn drop(&mut self) {
        unregister_cleanup_dir(&self.path);
    }
}

pub(crate) struct SignalCleanupGuard {
    stop: Arc<(Mutex<bool>, Condvar)>,
    sig_ids: Vec<SigId>,
    watcher: Option<thread::JoinHandle<()>>,
}

impl SignalCleanupGuard {
    pub(crate) fn install() -> Result<Self> {
        let sigint = Arc::new(AtomicBool::new(false));
        let sigterm = Arc::new(AtomicBool::new(false));
        let sighup = Arc::new(AtomicBool::new(false));
        let id_int = signal_hook::flag::register(SIGINT, Arc::clone(&sigint))
            .context("registering SIGINT cleanup handler")?;
        let id_term = signal_hook::flag::register(SIGTERM, Arc::clone(&sigterm))
            .context("registering SIGTERM cleanup handler")?;
        let id_hup = signal_hook::flag::register(SIGHUP, Arc::clone(&sighup))
            .context("registering SIGHUP cleanup handler")?;
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let stop_thread = Arc::clone(&stop);
        let watcher = thread::Builder::new()
            .name("capture-signal-cleanup".to_owned())
            .spawn(move || {
                let (lock, wake) = &*stop_thread;
                loop {
                    let triggered = if sigterm.load(Ordering::Acquire) {
                        Some(SIGTERM)
                    } else if sigint.load(Ordering::Acquire) {
                        Some(SIGINT)
                    } else if sighup.load(Ordering::Acquire) {
                        Some(SIGHUP)
                    } else {
                        None
                    };
                    if let Some(sig) = triggered {
                        run_registered_cleanup();
                        std::process::exit(128 + sig);
                    }
                    let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    if *guard {
                        break;
                    }
                    let _ = wake.wait_timeout(guard, Duration::from_millis(50));
                }
            })
            .context("spawning capture signal cleanup watcher")?;
        Ok(Self {
            stop,
            sig_ids: vec![id_int, id_term, id_hup],
            watcher: Some(watcher),
        })
    }
}

impl Drop for SignalCleanupGuard {
    fn drop(&mut self) {
        let (lock, wake) = &*self.stop;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        wake.notify_one();
        if let Some(handle) = self.watcher.take() {
            let _ = handle.join();
        }
        for id in self.sig_ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

pub(crate) fn create_dir_0700(path: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .with_context(|| format!("creating 0700 directory `{}`", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("setting 0700 permissions on `{}`", path.display()))?;
    Ok(())
}

pub(crate) fn write_file_with_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("replacing `{}`", path.display()));
        }
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .with_context(|| format!("creating `{}` with mode {mode:o}", path.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("writing `{}`", path.display()))?;
    Ok(())
}

#[derive(Debug)]
pub(crate) struct IsolationLeakError(String);

impl IsolationLeakError {
    pub(crate) fn new(detail: impl Into<String>) -> Self {
        Self(detail.into())
    }
}

impl std::fmt::Display for IsolationLeakError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "isolation leak: {}", self.0)
    }
}

impl std::error::Error for IsolationLeakError {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    mtime_nanos: u128,
}

pub(crate) struct IsolatedHome {
    _scratch: TempDir,
    _tmux_tmp: TempDir,
    _scratch_guard: CleanupDirGuard,
    _tmux_guard: CleanupDirGuard,
    pub(crate) scratch_root: PathBuf,
    pub(crate) tmux_tmpdir: PathBuf,
    pub(crate) home: PathBuf,
    pub(crate) xdg_config: PathBuf,
    pub(crate) xdg_data: PathBuf,
    pub(crate) xdg_state: PathBuf,
    pub(crate) xdg_cache: PathBuf,
    pub(crate) xdg_runtime: PathBuf,
    pub(crate) tmp_dir: PathBuf,
    pub(crate) rimz_home: PathBuf,
    pub(crate) shim_bin: PathBuf,
    pub(crate) provider_home: PathBuf,
    pub(crate) workspace: PathBuf,
    pub(crate) other_workspaces: BTreeMap<String, PathBuf>,
    pub(crate) cred_env: BTreeMap<String, String>,
    pub(crate) extra_secrets: Vec<String>,
    real_home: PathBuf,
    real_home_snapshot: BTreeMap<PathBuf, FileFingerprint>,
    created_at: SystemTime,
    cred_source_digest: Option<(PathBuf, String)>,
    cred_copy_digest: Option<(PathBuf, String)>,
}

impl IsolatedHome {
    pub(crate) fn create(
        recipe: &Recipe,
        scenario: Option<&ScenarioRecipe>,
        real_home: &Path,
    ) -> Result<Self> {
        let scratch_kind = scenario
            .and_then(|s| s.scratch_root)
            .unwrap_or(recipe.isolation.scratch_root);
        let dir_perms = fs::Permissions::from_mode(0o700);
        let scratch = match scratch_kind {
            ScratchRootKind::Tmp => {
                let base = Path::new("/tmp");
                if base.is_dir() {
                    tempfile::Builder::new()
                        .prefix("rimz-cap-")
                        .permissions(dir_perms.clone())
                        .tempdir_in(base)
                        .context("creating isolated scratch root in /tmp")?
                } else {
                    tempfile::Builder::new()
                        .prefix("rimz-cap-")
                        .permissions(dir_perms.clone())
                        .tempdir()
                        .context("creating isolated scratch root in temp dir")?
                }
            }
            ScratchRootKind::NonTmp => {
                let base = Path::new("/var/tmp");
                if base.is_dir() {
                    tempfile::Builder::new()
                        .prefix("rimz-cap-")
                        .permissions(dir_perms.clone())
                        .tempdir_in(base)
                        .context("creating isolated scratch root in /var/tmp")?
                } else {
                    tempfile::Builder::new()
                        .prefix("rimz-cap-")
                        .permissions(dir_perms.clone())
                        .tempdir()
                        .context("creating isolated scratch root")?
                }
            }
        };
        let tmux_tmp = tempfile::Builder::new()
            .prefix("rc")
            .permissions(dir_perms)
            .tempdir_in("/tmp")
            .context("creating short TMUX_TMPDIR")?;

        let scratch_root = scratch.path().to_path_buf();
        let tmux_tmpdir = tmux_tmp.path().to_path_buf();
        let scratch_guard = CleanupDirGuard::new(scratch_root.clone());
        let tmux_guard = CleanupDirGuard::new(tmux_tmpdir.clone());
        let home = scratch_root.join("home");
        let xdg_config = home.join(".config");
        let xdg_data = home.join(".local/share");
        let xdg_state = home.join(".local/state");
        let xdg_cache = home.join(".cache");
        let xdg_runtime = scratch_root.join("run");
        let tmp_dir = scratch_root.join("tmp");
        let rimz_home = scratch_root.join("rimz");
        let shim_bin = scratch_root.join("bin");
        let provider_home = match recipe.isolation.provider_home_rel.as_deref() {
            Some(rel) if !rel.is_empty() => home.join(rel),
            _ => home.join(".provider"),
        };
        let workspace = scratch_root.join("ws");

        for dir in [
            &home,
            &xdg_config,
            &xdg_data,
            &xdg_state,
            &xdg_cache,
            &xdg_runtime,
            &tmp_dir,
            &rimz_home,
            &shim_bin,
            &provider_home,
            &workspace,
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("creating isolated dir `{}`", dir.display()))?;
        }
        fs::set_permissions(&xdg_runtime, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 0700 `{}`", xdg_runtime.display()))?;

        let mut other_workspaces = BTreeMap::new();
        if let Some(sc) = scenario {
            for name in &sc.extra_workspaces {
                let dir = scratch_root.join(format!("ws-{name}"));
                fs::create_dir_all(&dir)
                    .with_context(|| format!("creating extra workspace `{}`", dir.display()))?;
                other_workspaces.insert(name.clone(), dir);
            }
        }

        let created_at = SystemTime::now();
        let real_home_snapshot = snapshot_leak_dirs(recipe, real_home)?;

        let mut isolated = Self {
            _scratch: scratch,
            _tmux_tmp: tmux_tmp,
            _scratch_guard: scratch_guard,
            _tmux_guard: tmux_guard,
            scratch_root,
            tmux_tmpdir,
            home,
            xdg_config,
            xdg_data,
            xdg_state,
            xdg_cache,
            xdg_runtime,
            tmp_dir,
            rimz_home,
            shim_bin,
            provider_home,
            workspace,
            other_workspaces,
            cred_env: BTreeMap::new(),
            extra_secrets: Vec::new(),
            real_home: real_home.to_path_buf(),
            real_home_snapshot,
            created_at,
            cred_source_digest: None,
            cred_copy_digest: None,
        };

        isolated.populate_workspace_and_seeds(recipe, scenario)?;
        Ok(isolated)
    }

    pub(crate) fn root_path(&self, root: PathRoot) -> &Path {
        match root {
            PathRoot::ProviderHome => &self.provider_home,
            PathRoot::Home => &self.home,
            PathRoot::Workspace => &self.workspace,
        }
    }

    pub(crate) fn resolve_workspace(&self, name: Option<&str>) -> Result<PathBuf> {
        match name {
            None | Some("sample") => Ok(self.workspace.clone()),
            Some(other) => self
                .other_workspaces
                .get(other)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("unknown workspace alias `{other}`")),
        }
    }

    pub(crate) fn render_template(
        &self,
        template: &str,
        extra: &BTreeMap<String, String>,
    ) -> String {
        let mut out = template
            .replace("{{provider_home}}", &self.provider_home.to_string_lossy())
            .replace("{{home}}", &self.home.to_string_lossy())
            .replace("{{workspace}}", &self.workspace.to_string_lossy())
            .replace("{{shim_bin}}", &self.shim_bin.to_string_lossy())
            .replace("{{rimz_home}}", &self.rimz_home.to_string_lossy());
        for (name, path) in &self.other_workspaces {
            out = out.replace(
                &format!("{{{{workspace:{name}}}}}"),
                &path.to_string_lossy(),
            );
        }
        for (key, val) in extra {
            out = out.replace(&format!("{{{{{key}}}}}"), val);
        }
        out
    }

    fn populate_workspace_and_seeds(
        &mut self,
        recipe: &Recipe,
        scenario: Option<&ScenarioRecipe>,
    ) -> Result<()> {
        let empty = BTreeMap::new();
        for seed in &recipe.isolation.seed_files {
            self.write_seed(seed.root, &seed.path, &seed.content, seed.mode, &empty)?;
        }
        if let Some(sc) = scenario {
            for seed in &sc.seed_files {
                self.write_seed(seed.root, &seed.path, &seed.content, seed.mode, &empty)?;
            }
            for (rel, content) in &sc.workspace_files {
                let target = self.workspace.join(rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::write(&target, self.render_template(content, &empty))
                    .with_context(|| format!("writing workspace file `{}`", target.display()))?;
            }
        }

        let trusted = scenario.and_then(|s| s.trusted).unwrap_or(true);
        if trusted && let Some(trust) = &recipe.isolation.trust_file {
            self.write_seed(trust.root, &trust.path, &trust.template, trust.mode, &empty)?;
        }

        let init_git = scenario
            .and_then(|s| s.init_git)
            .unwrap_or(recipe.isolation.init_git);
        if init_git {
            self.init_git_repo(&self.workspace)?;
            for dir in self.other_workspaces.values() {
                self.init_git_repo(dir)?;
            }
        }
        Ok(())
    }

    fn write_seed(
        &self,
        root: PathRoot,
        rel: &str,
        content: &str,
        mode: Option<u32>,
        extra: &BTreeMap<String, String>,
    ) -> Result<()> {
        let target = self.root_path(root).join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let rendered = self.render_template(content, extra);
        if let Some(mode) = mode {
            write_file_with_mode(&target, rendered.as_bytes(), mode)
                .with_context(|| format!("writing seed file `{}`", target.display()))?;
        } else {
            fs::write(&target, rendered)
                .with_context(|| format!("writing seed file `{}`", target.display()))?;
        }
        Ok(())
    }

    fn init_git_repo(&self, dir: &Path) -> Result<()> {
        let readme = dir.join("README.md");
        if !readme.exists() {
            fs::write(&readme, "# sample\n")?;
        }
        let run_git = |args: &[&str]| -> Result<()> {
            let status = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env_clear()
                .env("HOME", &self.home)
                .env("PATH", "/usr/local/bin:/usr/bin:/bin")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_AUTHOR_NAME", "Sample")
                .env("GIT_AUTHOR_EMAIL", "sample@example.invalid")
                .env("GIT_COMMITTER_NAME", "Sample")
                .env("GIT_COMMITTER_EMAIL", "sample@example.invalid")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .with_context(|| format!("running git {:?}", args))?;
            if !status.success() {
                bail!("git {:?} exited with {status}", args);
            }
            Ok(())
        };
        run_git(&["init", "-q", "-b", "main"])?;
        run_git(&["add", "."])?;
        run_git(&["commit", "-q", "-m", "init"])?;
        Ok(())
    }

    pub(crate) fn build_env(
        &self,
        recipe: &Recipe,
        scenario: Option<&ScenarioRecipe>,
        provider_bin: &Path,
        rimz_bin: &Path,
        recorder_shim: Option<&Path>,
        include_credentials: bool,
    ) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert("HOME".to_owned(), self.home.to_string_lossy().into_owned());
        env.insert(
            "XDG_CONFIG_HOME".to_owned(),
            self.xdg_config.to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_DATA_HOME".to_owned(),
            self.xdg_data.to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_STATE_HOME".to_owned(),
            self.xdg_state.to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_CACHE_HOME".to_owned(),
            self.xdg_cache.to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_RUNTIME_DIR".to_owned(),
            self.xdg_runtime.to_string_lossy().into_owned(),
        );
        env.insert(
            "TMPDIR".to_owned(),
            self.tmp_dir.to_string_lossy().into_owned(),
        );
        env.insert(
            "RIMZ_HOME".to_owned(),
            self.rimz_home.to_string_lossy().into_owned(),
        );
        env.insert(
            "TMUX_TMPDIR".to_owned(),
            self.tmux_tmpdir.to_string_lossy().into_owned(),
        );
        env.insert("TERM".to_owned(), "xterm-256color".to_owned());
        env.insert("LANG".to_owned(), "C.UTF-8".to_owned());
        env.insert("LC_ALL".to_owned(), "C.UTF-8".to_owned());
        env.insert("USER".to_owned(), "sample".to_owned());
        env.insert("LOGNAME".to_owned(), "sample".to_owned());
        env.insert("SHELL".to_owned(), "/bin/sh".to_owned());

        let mut path_parts: Vec<String> = Vec::new();
        if recipe.hooks.route == HookRouteKind::PathShim {
            path_parts.push(self.shim_bin.to_string_lossy().into_owned());
        }
        if let Some(parent) = provider_bin.parent() {
            path_parts.push(parent.to_string_lossy().into_owned());
        }
        if let Some(parent) = rimz_bin.parent() {
            let p = parent.to_string_lossy().into_owned();
            if !path_parts.contains(&p) {
                path_parts.push(p);
            }
        }
        for standard in ["/usr/local/bin", "/usr/bin", "/bin"] {
            if !path_parts.iter().any(|p| p == standard) {
                path_parts.push(standard.to_owned());
            }
        }
        if let Ok(existing) = std::env::var("PATH") {
            for seg in existing.split(':') {
                if !seg.is_empty() && !path_parts.iter().any(|p| p == seg) {
                    path_parts.push(seg.to_owned());
                }
            }
        }
        env.insert("PATH".to_owned(), path_parts.join(":"));

        if let Some(var) = &recipe.isolation.provider_home_env {
            env.insert(
                var.clone(),
                self.provider_home.to_string_lossy().into_owned(),
            );
        }

        let mut tpl_vars = BTreeMap::new();
        tpl_vars.insert(
            "provider_bin".to_owned(),
            provider_bin.to_string_lossy().into_owned(),
        );
        tpl_vars.insert(
            "rimz_bin".to_owned(),
            rimz_bin.to_string_lossy().into_owned(),
        );
        if let Some(shim) = recorder_shim {
            tpl_vars.insert(
                "recorder_shim".to_owned(),
                shim.to_string_lossy().into_owned(),
            );
        }

        if recipe.hooks.route == HookRouteKind::RimzBinEnv
            && let Some(shim) = recorder_shim
        {
            env.insert("RIMZ_BIN".to_owned(), shim.to_string_lossy().into_owned());
        }

        for (k, v) in &recipe.isolation.base_env {
            env.insert(k.clone(), self.render_template(v, &tpl_vars));
        }
        if let Some(sc) = scenario {
            for (k, v) in &sc.extra_env {
                env.insert(k.clone(), self.render_template(v, &tpl_vars));
            }
        }
        if include_credentials {
            for (k, v) in &self.cred_env {
                env.insert(k.clone(), v.clone());
            }
        }
        env
    }

    pub(crate) fn install_hooks(
        &self,
        recipe: &Recipe,
        scenario: Option<&ScenarioRecipe>,
        provider_bin: &Path,
        rimz_bin: &Path,
        recorder_shim: Option<&Path>,
    ) -> Result<()> {
        let should_install = scenario
            .and_then(|s| s.install_hooks)
            .unwrap_or(!recipe.hooks.install_command.is_empty());
        if !should_install || recipe.hooks.install_command.is_empty() {
            return Ok(());
        }

        let mut tpl_vars = BTreeMap::new();
        tpl_vars.insert(
            "provider_bin".to_owned(),
            provider_bin.to_string_lossy().into_owned(),
        );
        tpl_vars.insert(
            "rimz_bin".to_owned(),
            rimz_bin.to_string_lossy().into_owned(),
        );
        if let Some(shim) = recorder_shim {
            tpl_vars.insert(
                "recorder_shim".to_owned(),
                shim.to_string_lossy().into_owned(),
            );
        }

        let args: Vec<String> = recipe
            .hooks
            .install_command
            .iter()
            .map(|a| self.render_template(a, &tpl_vars))
            .collect();
        let env = self.build_env(
            recipe,
            scenario,
            provider_bin,
            rimz_bin,
            recorder_shim,
            false,
        );

        let output = Command::new(rimz_bin)
            .args(&args)
            .current_dir(&self.workspace)
            .env_clear()
            .envs(&env)
            .output()
            .with_context(|| format!("running `{}` {:?}", rimz_bin.display(), args))?;
        if !output.status.success() {
            bail!(
                "hook install `{}` {:?} failed ({}): {}",
                rimz_bin.display(),
                args,
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }

        for expected in &recipe.hooks.expected_installed_files {
            let under_provider = self.provider_home.join(expected);
            let under_home = self.home.join(expected);
            if !under_provider.exists() && !under_home.exists() {
                bail!(
                    "expected hook file `{expected}` not created under isolated home or provider_home"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn stage_credentials(
        &mut self,
        recipe: &Recipe,
        scenario: &ScenarioRecipe,
        cred_source: &Path,
        provider_bin: &Path,
        rimz_bin: &Path,
    ) -> Result<()> {
        if !cred_source.exists() {
            bail!(
                "credential source path `{}` does not exist",
                cred_source.display()
            );
        }
        match recipe.credentials.mode {
            CredentialMode::None => Ok(()),
            CredentialMode::EnvFileValue => {
                let target_env = recipe.credentials.target_env.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("credentials.target_env missing for env_file_value")
                })?;
                let bytes = fs::read(cred_source).with_context(|| {
                    format!("reading credential token file `{}`", cred_source.display())
                })?;
                let raw = std::str::from_utf8(&bytes).with_context(|| {
                    format!(
                        "decoding credential token file `{}` as UTF-8",
                        cred_source.display()
                    )
                })?;
                reject_forbidden_credential_fields(
                    cred_source,
                    &bytes,
                    &recipe.credentials.scrub_json_fields,
                )?;
                let token = raw.trim();
                if token.is_empty() {
                    bail!("credential token file `{}` is empty", cred_source.display());
                }
                if recipe.credentials.forbid_rotation {
                    let digest = sha256_bytes(&bytes);
                    self.cred_source_digest = Some((cred_source.to_path_buf(), digest));
                }
                if !self.extra_secrets.iter().any(|s| s == token) {
                    self.extra_secrets.push(token.to_owned());
                }
                self.cred_env
                    .insert(target_env.to_owned(), token.to_owned());
                Ok(())
            }
            CredentialMode::EnvPathInPlace => {
                let target_env = recipe.credentials.target_env.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("credentials.target_env missing for env_path_in_place")
                })?;
                if cred_source.is_file() {
                    let bytes = fs::read(cred_source).with_context(|| {
                        format!("reading credential file `{}`", cred_source.display())
                    })?;
                    let digest = sha256_bytes(&bytes);
                    self.cred_source_digest = Some((cred_source.to_path_buf(), digest));
                    collect_secrets_from_bytes(&bytes, &mut self.extra_secrets);
                }
                self.cred_env.insert(
                    target_env.to_owned(),
                    cred_source.to_string_lossy().into_owned(),
                );
                Ok(())
            }
            CredentialMode::SqliteCredentialScrubRefresh => {
                let db_rel = recipe.credentials.db_rel_path.as_deref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "credentials.db_rel_path missing for sqlite_credential_scrub_refresh"
                    )
                })?;
                let table = recipe.credentials.table.as_deref().unwrap_or("credential");
                let placeholder = recipe
                    .credentials
                    .scrub_placeholder
                    .as_deref()
                    .unwrap_or("revoked-capture-placeholder");

                let env =
                    self.build_env(recipe, Some(scenario), provider_bin, rimz_bin, None, false);
                let mut tpl_vars = BTreeMap::new();
                tpl_vars.insert(
                    "provider_bin".to_owned(),
                    provider_bin.to_string_lossy().into_owned(),
                );
                for cmd_spec in &recipe.credentials.init_commands {
                    if cmd_spec.is_empty() {
                        continue;
                    }
                    let prog = self.render_template(&cmd_spec[0], &tpl_vars);
                    let args: Vec<String> = cmd_spec[1..]
                        .iter()
                        .map(|a| self.render_template(a, &tpl_vars))
                        .collect();
                    let status = Command::new(&prog)
                        .args(&args)
                        .current_dir(&self.workspace)
                        .env_clear()
                        .envs(&env)
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .with_context(|| {
                            format!("running credential db init `{prog}` {:?}", args)
                        })?;
                    if !status.success() {
                        bail!("credential db init `{prog}` {:?} failed ({status})", args);
                    }
                }

                let dest_db = self.root_path(recipe.credentials.dest_root).join(db_rel);
                if !dest_db.is_file() {
                    bail!(
                        "initialized scratch database `{}` not found",
                        dest_db.display()
                    );
                }
                copy_scrubbed_sqlite_table(
                    cred_source,
                    &dest_db,
                    table,
                    &recipe.credentials.scrub_json_fields,
                    placeholder,
                    &mut self.extra_secrets,
                )?;
                Ok(())
            }
            CredentialMode::CopyFile => {
                let rel = recipe.credentials.dest_rel_path.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("credentials.dest_rel_path missing for copy_file")
                })?;
                let bytes = fs::read(cred_source).with_context(|| {
                    format!("reading credential file `{}`", cred_source.display())
                })?;
                reject_forbidden_credential_fields(
                    cred_source,
                    &bytes,
                    &recipe.credentials.scrub_json_fields,
                )?;
                let source_digest = if recipe.credentials.forbid_rotation {
                    let digest = sha256_bytes(&bytes);
                    self.cred_source_digest = Some((cred_source.to_path_buf(), digest.clone()));
                    Some(digest)
                } else {
                    None
                };
                collect_secrets_from_bytes(&bytes, &mut self.extra_secrets);
                let dest = self.root_path(recipe.credentials.dest_root).join(rel);
                write_file_with_mode(&dest, &bytes, 0o600).with_context(|| {
                    format!(
                        "copying credential file `{}` to `{}`",
                        cred_source.display(),
                        dest.display()
                    )
                })?;
                if let Some(digest) = source_digest {
                    self.cred_copy_digest = Some((dest, digest));
                }
                Ok(())
            }
        }
    }

    pub(crate) fn verify_no_leaks(&self, recipe: &Recipe) -> Result<()> {
        for forbidden in &recipe.credentials.forbidden_scratch_files {
            let under_provider = self.provider_home.join(forbidden);
            if under_provider.exists() {
                return Err(IsolationLeakError::new(format!(
                    "forbidden scratch file `{}` exists",
                    under_provider.display()
                ))
                .into());
            }
            let under_home = self.home.join(forbidden);
            if under_home.exists() {
                return Err(IsolationLeakError::new(format!(
                    "forbidden scratch file `{}` exists",
                    under_home.display()
                ))
                .into());
            }
        }

        if let Some((source_path, before_digest)) = &self.cred_source_digest {
            let after_digest = sha256_file(source_path)?;
            if after_digest != *before_digest {
                return Err(IsolationLeakError::new(format!(
                    "credential source `{}` was modified during capture",
                    source_path.display()
                ))
                .into());
            }
        }
        if let Some((copy_path, before_digest)) = &self.cred_copy_digest {
            if !copy_path.exists() {
                return Err(IsolationLeakError::new(format!(
                    "staged scratch credential `{}` was removed during capture",
                    copy_path.display()
                ))
                .into());
            }
            let after_digest = sha256_file(copy_path)?;
            if after_digest != *before_digest {
                return Err(IsolationLeakError::new(format!(
                    "staged scratch credential `{}` was rotated or modified during capture",
                    copy_path.display()
                ))
                .into());
            }
        }

        let after = snapshot_leak_dirs(recipe, &self.real_home)?;
        let mut leaks = Vec::new();
        for (path, fp_after) in &after {
            match self.real_home_snapshot.get(path) {
                None => leaks.push(format!("created `{}`", path.display())),
                Some(fp_before) if fp_before != fp_after => {
                    leaks.push(format!("modified `{}`", path.display()))
                }
                _ => {}
            }
        }
        for path in self.real_home_snapshot.keys() {
            if !after.contains_key(path) {
                leaks.push(format!("deleted `{}`", path.display()));
            }
        }
        if !leaks.is_empty() {
            return Err(IsolationLeakError::new(format!(
                "outside isolated home: {}",
                leaks.join(", ")
            ))
            .into());
        }
        scan_real_home_for_scratch_marker(
            recipe,
            &self.real_home,
            &self.scratch_root,
            self.created_at,
        )?;
        Ok(())
    }

    pub(crate) fn teardown_and_verify(self, recipe: &Recipe) -> Result<()> {
        self.verify_no_leaks(recipe)?;
        let scratch_path = self.scratch_root.clone();
        let tmux_path = self.tmux_tmpdir.clone();
        drop(self);
        if scratch_path.exists() {
            bail!(
                "scratch root `{}` survived teardown",
                scratch_path.display()
            );
        }
        if tmux_path.exists() {
            bail!("tmux tmpdir `{}` survived teardown", tmux_path.display());
        }
        Ok(())
    }
}

fn snapshot_leak_dirs(
    recipe: &Recipe,
    real_home: &Path,
) -> Result<BTreeMap<PathBuf, FileFingerprint>> {
    let mut out = BTreeMap::new();
    let ignore_dirs: BTreeSet<&str> = recipe
        .isolation
        .leak_ignore_dirs
        .iter()
        .map(String::as_str)
        .collect();
    let ignore_files = &recipe.isolation.leak_ignore_files;

    for rel in &recipe.isolation.real_home_leak_dirs {
        let root = real_home.join(rel);
        let Ok(meta) = fs::metadata(&root) else {
            continue;
        };
        if meta.is_file() {
            let name_str = root
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            if ignore_files
                .iter()
                .any(|pat| matches_glob_pattern(name_str.as_ref(), pat))
            {
                continue;
            }
            let mtime_nanos = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            out.insert(
                root,
                FileFingerprint {
                    len: meta.len(),
                    mtime_nanos,
                },
            );
        } else if meta.is_dir() {
            walk_fingerprints(&root, &ignore_dirs, ignore_files, &mut out)?;
        }
    }
    Ok(out)
}

fn walk_fingerprints(
    dir: &Path,
    ignore_dirs: &BTreeSet<&str>,
    ignore_files: &[String],
    out: &mut BTreeMap<PathBuf, FileFingerprint>,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if ignore_dirs.contains(name_str.as_ref()) {
                continue;
            }
            walk_fingerprints(&path, ignore_dirs, ignore_files, out)?;
        } else if meta.is_file() {
            if ignore_files
                .iter()
                .any(|pat| matches_glob_pattern(name_str.as_ref(), pat))
            {
                continue;
            }
            let mtime_nanos = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            out.insert(
                path,
                FileFingerprint {
                    len: meta.len(),
                    mtime_nanos,
                },
            );
        }
    }
    Ok(())
}

fn matches_glob_pattern(name: &str, pattern: &str) -> bool {
    let mut parts = pattern.split('*');
    let Some(first) = parts.next() else {
        return name == pattern;
    };
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for mid in parts {
        let Some(idx) = rest.find(mid) else {
            return false;
        };
        rest = &rest[idx + mid.len()..];
    }
    rest.ends_with(last)
}

fn scan_real_home_for_scratch_marker(
    recipe: &Recipe,
    real_home: &Path,
    scratch_root: &Path,
    created_at: SystemTime,
) -> Result<()> {
    const MAX_SCAN_BYTES: u64 = 20 * 1024 * 1024;
    let Some(marker_os) = scratch_root.file_name() else {
        return Ok(());
    };
    let marker = marker_os.to_string_lossy();
    if marker.is_empty() {
        return Ok(());
    }
    let cutoff = created_at
        .checked_sub(Duration::from_secs(2))
        .unwrap_or(UNIX_EPOCH);

    for rel in &recipe.isolation.real_home_leak_dirs {
        let root = real_home.join(rel);
        let Ok(meta) = fs::metadata(&root) else {
            continue;
        };
        if meta.is_file() {
            if meta.len() <= MAX_SCAN_BYTES
                && meta.modified().is_ok_and(|mtime| mtime >= cutoff)
                && let Ok(bytes) = fs::read(&root)
                && String::from_utf8_lossy(&bytes).contains(marker.as_ref())
            {
                return Err(IsolationLeakError::new(format!(
                    "real home file `{}` references scratch dir `{marker}`",
                    root.display()
                ))
                .into());
            }
        } else if meta.is_dir() {
            walk_marker_scan(&root, &marker, cutoff, MAX_SCAN_BYTES)?;
        }
    }
    Ok(())
}

fn walk_marker_scan(dir: &Path, marker: &str, cutoff: SystemTime, max_bytes: u64) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.contains(marker) {
            return Err(IsolationLeakError::new(format!(
                "real home entry `{}` references scratch dir `{marker}`",
                path.display()
            ))
            .into());
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_marker_scan(&path, marker, cutoff, max_bytes)?;
        } else if meta.is_file()
            && meta.len() <= max_bytes
            && meta.modified().is_ok_and(|mtime| mtime >= cutoff)
            && let Ok(bytes) = fs::read(&path)
            && String::from_utf8_lossy(&bytes).contains(marker)
        {
            return Err(IsolationLeakError::new(format!(
                "real home file `{}` references scratch dir `{marker}`",
                path.display()
            ))
            .into());
        }
    }
    Ok(())
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading `{}`", path.display()))?;
    Ok(sha256_bytes(&bytes))
}

fn copy_scrubbed_sqlite_table(
    source_db: &Path,
    dest_db: &Path,
    table: &str,
    scrub_json_fields: &[String],
    placeholder: &str,
    extra_secrets: &mut Vec<String>,
) -> Result<()> {
    if !table
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        bail!("invalid SQLite table identifier `{table}`");
    }
    let uri = format!(
        "file:{}?mode=ro&immutable=1",
        source_db
            .to_string_lossy()
            .replace('?', "%3F")
            .replace('#', "%23")
    );
    let src = Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| {
        format!(
            "opening credential source db `{}` read-only",
            source_db.display()
        )
    })?;

    let mut pragma = src.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
    let columns: Vec<String> = pragma
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if columns.is_empty() {
        bail!(
            "credential table `{table}` not found in `{}`",
            source_db.display()
        );
    }

    let col_list = columns
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let mut select = src.prepare(&format!("SELECT {col_list} FROM \"{table}\""))?;
    let mut rows_to_insert: Vec<Vec<rusqlite::types::Value>> = Vec::new();

    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let mut vals = Vec::with_capacity(columns.len());
        for idx in 0..columns.len() {
            let mut val: rusqlite::types::Value = row.get(idx)?;
            if let rusqlite::types::Value::Text(ref text) = val
                && let Ok(mut parsed) = serde_json::from_str::<Value>(text)
            {
                collect_json_secrets(&parsed, extra_secrets);
                scrub_json_value(&mut parsed, scrub_json_fields, placeholder);
                val = rusqlite::types::Value::Text(serde_json::to_string(&parsed)?);
            }
            vals.push(val);
        }
        rows_to_insert.push(vals);
    }
    drop(rows);
    drop(select);
    drop(pragma);
    drop(src);

    let mut dst = Connection::open(dest_db)
        .with_context(|| format!("opening scratch db `{}`", dest_db.display()))?;
    let tx = dst.transaction()?;
    tx.execute(&format!("DELETE FROM \"{table}\""), [])?;
    let placeholders = (1..=columns.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let insert_sql = format!("INSERT INTO \"{table}\" ({col_list}) VALUES ({placeholders})");
    {
        let mut stmt = tx.prepare(&insert_sql)?;
        for row_vals in rows_to_insert {
            stmt.execute(rusqlite::params_from_iter(row_vals))?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn scrub_json_value(value: &mut Value, scrub_fields: &[String], placeholder: &str) {
    match value {
        Value::Object(map) => {
            for (key, val) in map.iter_mut() {
                if scrub_fields.iter().any(|field| field == key) && !val.is_null() {
                    *val = Value::String(placeholder.to_owned());
                } else {
                    scrub_json_value(val, scrub_fields, placeholder);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_json_value(item, scrub_fields, placeholder);
            }
        }
        _ => {}
    }
}

fn credential_yaml_options() -> Options {
    let mut opts = Options::default();
    opts.duplicate_keys = DuplicateKeyPolicy::Error;
    opts.non_finite_float_policy = NonFiniteFloatPolicy::AsString;
    opts.with_snippet = false;
    opts
}

fn summarize_credential_parse_error(err: &serde_saphyr::Error) -> String {
    let inner = match err.without_snippet() {
        serde_saphyr::Error::AliasError { error, .. } => error.without_snippet(),
        other => other,
    };
    let kind = match inner {
        serde_saphyr::Error::DuplicateMappingKey { .. } => "duplicate key",
        serde_saphyr::Error::Eof { .. } => "unexpected end of input",
        serde_saphyr::Error::Budget { .. } => "budget limit exceeded",
        _ => "syntax or structure error",
    };
    match err.location() {
        Some(loc) if loc.line() > 0 && loc.column() > 0 => {
            format!("{kind} at line {}, column {}", loc.line(), loc.column())
        }
        Some(loc) if loc.line() > 0 => format!("{kind} at line {}", loc.line()),
        _ => kind.to_owned(),
    }
}

fn parse_credential_documents(raw: &str) -> Result<Vec<Value>> {
    serde_saphyr::from_multiple_with_options::<Value>(raw, credential_yaml_options())
        .map_err(|err| anyhow::anyhow!("{}", summarize_credential_parse_error(&err)))
}

fn has_structured_credential_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("json")
                || ext.eq_ignore_ascii_case("yaml")
                || ext.eq_ignore_ascii_case("yml")
        })
}

fn reject_forbidden_credential_fields(
    path: &Path,
    bytes: &[u8],
    forbidden_fields: &[String],
) -> Result<()> {
    if forbidden_fields.is_empty() {
        return Ok(());
    }
    let raw = std::str::from_utf8(bytes).map_err(|_| {
        anyhow::anyhow!(
            "refusing non-UTF-8 credential source `{}` while checking forbidden fields",
            path.display()
        )
    })?;
    match parse_credential_documents(raw) {
        Ok(docs) => {
            for doc in &docs {
                if let Some(field) = find_forbidden_json_field(doc, forbidden_fields) {
                    bail!(
                        "refusing credential source `{}` containing forbidden field `{field}`",
                        path.display()
                    );
                }
            }
            Ok(())
        }
        Err(err) => {
            let trimmed = raw.trim_start();
            let looks_structured =
                has_structured_credential_extension(path) || trimmed.starts_with(['{', '[']);
            let mentions_forbidden = forbidden_fields
                .iter()
                .any(|field| !field.is_empty() && raw.contains(field.as_str()));
            if looks_structured || mentions_forbidden {
                bail!(
                    "refusing unparseable credential source `{}` while checking forbidden fields: {err}",
                    path.display()
                );
            }
            Ok(())
        }
    }
}

fn find_forbidden_json_field(value: &Value, forbidden_fields: &[String]) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                let non_empty =
                    !val.is_null() && val.as_str().is_none_or(|text| !text.trim().is_empty());
                if non_empty && forbidden_fields.iter().any(|field| field == key) {
                    return Some(key.clone());
                }
                if let Some(found) = find_forbidden_json_field(val, forbidden_fields) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_forbidden_json_field(item, forbidden_fields)),
        _ => None,
    }
}

fn collect_secrets_from_bytes(bytes: &[u8], out: &mut Vec<String>) {
    let Ok(raw) = std::str::from_utf8(bytes) else {
        return;
    };
    if let Ok(docs) = parse_credential_documents(raw) {
        for doc in &docs {
            collect_json_secrets(doc, out);
        }
    }
}

fn collect_json_secrets(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                let lower = key.to_ascii_lowercase();
                if let Value::String(text) = val
                    && text.len() >= 8
                    && (lower.contains("token")
                        || lower.contains("secret")
                        || lower.contains("access")
                        || lower.contains("refresh")
                        || lower.contains("key")
                        || lower.contains("email"))
                    && !out.contains(text)
                {
                    out.push(text.clone());
                }
                collect_json_secrets(val, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_json_secrets(item, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests;
