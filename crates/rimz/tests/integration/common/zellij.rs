//! Hermetic process namespace for live Zellij integration tests.

use std::path::{Path, PathBuf};
use std::process::Command;

use portable_pty::CommandBuilder;
use rimz::testkit::sandbox::{SandboxSpec, TestSandbox};
use tempfile::TempDir;

use super::env::LOGIN_PROFILE;
use super::{CommandTimeoutExt, ScrubSessionEnvExt};

/// The `config.kdl` every test-born Zellij server reads: stock behavior without
/// the first-run wizard or tips UI, plus the room options RimZ pins in its birth
/// layout. A detached server honors the config file, so a test layout that
/// stands in for a room gets the room's pane representation without restating
/// it. `stacked_pane_list false` keeps collapsed stack members unsuppressed,
/// each with its own rect, as in a RimZ room.
pub(super) const HERMETIC_CONFIG_KDL: &str =
    "show_startup_tips false\nshow_release_notes false\nstacked_pane_list false\n";

/// Owns the private HOME, XDG, and temporary-file surface shared by one
/// Zellij test server and all of its clients.
pub struct ZellijNamespace {
    sandbox: TestSandbox,
    _root: TempDir,
}

impl ZellijNamespace {
    pub fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("rz")
            .rand_bytes(6)
            .tempdir()
            .expect("zellij namespace tempdir");
        let root_path = root
            .path()
            .canonicalize()
            .unwrap_or_else(|_| root.path().to_path_buf());
        let sandbox = TestSandbox::arm(
            SandboxSpec {
                home_root: root_path.clone(),
                runtime_root: root_path.clone(),
            },
            &super::shim::cargo_bin("rimz-test-reaper", env!("CARGO_BIN_EXE_rimz-test-reaper")),
        )
        .expect("arm Zellij namespace reaper");
        let config_dir = root_path.join(".config/zellij");
        std::fs::create_dir_all(&config_dir).expect("zellij config dir");
        std::fs::write(config_dir.join("config.kdl"), HERMETIC_CONFIG_KDL)
            .expect("zellij config.kdl");
        std::fs::write(root_path.join(".profile"), LOGIN_PROFILE).expect("zellij login .profile");
        Self {
            sandbox,
            _root: root,
        }
    }

    pub fn path(&self) -> &Path {
        self.sandbox.home_root()
    }

    /// Build a short-lived control command scoped to this namespace.
    pub fn command(&self) -> Command {
        Self::command_at(self.path())
    }

    /// Build a control command from a path retained by a managed client or
    /// helper while the owning namespace remains alive.
    pub(crate) fn command_at(path: &Path) -> Command {
        let mut command = Command::new("zellij");
        command.scrub_session_env();
        Self::pin_command_at(path, &mut command);
        command
    }

    /// Scope a long-lived PTY child to the same namespace as control calls,
    /// reapplied each time a self-healing client respawns.
    pub(crate) fn pin_pty_at(path: &Path, command: &mut CommandBuilder) {
        command.scrub_session_env();
        command.env("XDG_RUNTIME_DIR", path);
        command.env("RIMZ_HOME", path);
        command.env("XDG_STATE_HOME", path);
        command.env("XDG_CONFIG_HOME", path);
        command.env("XDG_CACHE_HOME", path);
        command.env("HOME", path);
        command.env("TMPDIR", path);
        command.env("ZELLIJ_CONFIG_DIR", path.join(".config/zellij"));
    }

    /// Point an `Env`-built command at this namespace's Zellij server so both
    /// share the socket base, config directory, and (on Linux, via
    /// `XDG_CACHE_HOME`) 0.46+ session-index cache root while keeping the
    /// command's `Env` home and store roots. On macOS Zellij resolves its cache
    /// root from `HOME`, so an `Env`/`ZellijNamespace` mix reads a different
    /// index there.
    pub fn pin_rimz(&self, command: &mut Command) {
        let path = self.path();
        command
            .env("XDG_RUNTIME_DIR", path)
            .env("XDG_CACHE_HOME", path)
            .env("TMPDIR", path)
            .env("ZELLIJ_CONFIG_DIR", path.join(".config/zellij"));
    }

    /// Best-effort teardown for an owned session.
    pub fn delete_session(&self, name: &str) {
        let _ = self
            .command()
            .args(["delete-session", name, "--force"])
            .bounded_output();
    }

    fn pin_command_at(path: &Path, command: &mut Command) {
        command
            .env("XDG_RUNTIME_DIR", path)
            .env("RIMZ_HOME", path)
            .env("XDG_STATE_HOME", path)
            .env("XDG_CONFIG_HOME", path)
            .env("XDG_CACHE_HOME", path)
            .env("HOME", path)
            .env("TMPDIR", path)
            .env("ZELLIJ_CONFIG_DIR", path.join(".config/zellij"));
    }
}

impl Default for ZellijNamespace {
    fn default() -> Self {
        Self::new()
    }
}

/// Zellij's platform cache directory for a child with `xdg_cache_home` and
/// `home`, matching `mux::zellij::session_index::zellij_cache_dir_for`.
pub fn zellij_cache_dir(xdg_cache_home: &Path, home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Caches/org.Zellij-Contributors.Zellij")
    } else {
        xdg_cache_home.join("zellij")
    }
}

#[test]
fn zellij_namespace_seeds_login_profile_in_home() {
    let namespace = ZellijNamespace::new();
    let profile = namespace.path().join(".profile");
    assert_eq!(
        std::fs::read_to_string(&profile).ok().as_deref(),
        Some("PATH=/nonexistent/rimz-test-login-path\n"),
        "ZellijNamespace::new must seed the login profile in {}",
        profile.display(),
    );
}
