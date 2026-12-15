use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const SENTINEL_ENV: &str = "RIMZ_TEST_READ_ONLY_SENTINEL";

pub const STUB_BINS: &[&str] = &[
    "git",
    "tmux",
    "zellij",
    "gh",
    "gt",
    "tput",
    "bwrap",
    "claude",
    "codex",
    "antigravity",
    "pi",
    "opencode",
    "hermes",
    "amp",
    "grok",
    "droid",
    "minimax",
    "kiro",
    "copilot",
    "qwen",
    "qoder",
    "kimi",
    "muse",
    "omp",
    "deepseek",
];

pub struct ReadOnlyChildEnv {
    pub home: PathBuf,
    pub rimz_home: PathBuf,
    pub xdg_state: PathBuf,
    pub xdg_cache: PathBuf,
    pub xdg_runtime: PathBuf,
    pub sentinel: PathBuf,
}

pub fn run_in_sandbox(child_env: &str, test_name: &str, body: impl FnOnce(ReadOnlyChildEnv)) {
    if std::env::var_os(child_env).is_none() {
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("home");
        let rimz_dir = home.join(".rimz");
        let xdg_state = sandbox.path().join("xdg-state");
        let xdg_cache = sandbox.path().join("xdg-cache");
        let xdg_runtime = sandbox.path().join("xdg-runtime");
        let stub_bin = sandbox.path().join("stub-bin");
        let sentinel = sandbox.path().join("spawned.sentinel");
        for dir in [
            &home,
            &rimz_dir,
            &xdg_state,
            &xdg_cache,
            &xdg_runtime,
            &stub_bin,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$0\" >> {:?}\nexit 99\n",
            sentinel
        );
        for bin in STUB_BINS {
            let path = stub_bin.join(bin);
            std::fs::write(&path, &script).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let orig_path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![stub_bin];
        paths.extend(std::env::split_paths(&orig_path));
        let path_env = std::env::join_paths(paths).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("HOME", &home)
            .env("RIMZ_HOME", &rimz_dir)
            .env("RIMZ_AGENTS_HOME", &rimz_dir)
            .env("RIMZ_UNIT_TEST_RIMZ_HOME", &rimz_dir)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("XDG_CACHE_HOME", &xdg_cache)
            .env("XDG_RUNTIME_DIR", &xdg_runtime)
            .env("PATH", path_env)
            .env(SENTINEL_ENV, &sentinel)
            .env(child_env, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !sentinel.exists(),
            "stub binary ran: {}",
            std::fs::read_to_string(&sentinel).unwrap_or_default()
        );
        return;
    }

    body(ReadOnlyChildEnv {
        home: PathBuf::from(std::env::var_os("HOME").unwrap()),
        rimz_home: PathBuf::from(std::env::var_os("RIMZ_HOME").unwrap()),
        xdg_state: PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap()),
        xdg_cache: PathBuf::from(std::env::var_os("XDG_CACHE_HOME").unwrap()),
        xdg_runtime: PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()),
        sentinel: PathBuf::from(std::env::var_os(SENTINEL_ENV).unwrap()),
    });
}

pub fn snapshot_tree(roots: &[&Path]) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        paths.sort();
        for path in paths {
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                out.insert(path.clone(), None);
                walk(&path, out);
            } else if meta.is_file() {
                let bytes = std::fs::read(&path).expect("snapshot read");
                out.insert(path, Some(bytes));
            }
        }
    }
    let mut out = BTreeMap::new();
    for root in roots {
        walk(root, &mut out);
    }
    out
}
