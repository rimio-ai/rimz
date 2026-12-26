use crate::config::LspServerConfig;
use crate::lsp::registry::{CrashCause, Entry, State};
use crate::lsp::{LspErr, admission, registry, server};
use crate::trust::{HeldItemRefusal, ItemState};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Serialize)]
pub struct Check {
    pub server: String,
    pub root: PathBuf,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Running {
        state: State,
    },
    Started {
        version: Option<String>,
    },
    Failed {
        cause: CrashCause,
        fix: String,
    },
    TimedOut {
        cause: CrashCause,
        fix: String,
    },
    Invalid {
        error: String,
        fix: String,
    },
    Held {
        item: String,
        state: ItemState,
        fix: String,
    },
}

pub fn check_startup(
    root: &Path,
    servers: &BTreeMap<String, LspServerConfig>,
    held: &BTreeMap<String, HeldItemRefusal>,
    entries: &[Entry],
) -> Vec<Check> {
    let (sender, receiver) = mpsc::channel();
    std::thread::scope(|scope| {
        for (name, refusal) in held {
            let _ = sender.send(Check {
                server: name.clone(),
                root: root.to_owned(),
                outcome: Outcome::Held {
                    item: refusal.held().selector(),
                    state: refusal.state(),
                    fix: refusal.remedy(),
                },
            });
        }
        for (name, config) in servers {
            if held.contains_key(name) {
                continue;
            }
            let outcome = match admission::select_server(root, name, config) {
                Ok(false) => continue,
                Err(error) => Some(Outcome::Invalid {
                    error: error.to_string(),
                    fix: format!("fix or remove [lsp.servers.{name}]"),
                }),
                Ok(true) => entries
                    .iter()
                    .find(|entry| {
                        entry.root == root
                            && entry.server == *name
                            && entry.state.is_running()
                            && (entry.broker_is_alive() || registry::is_live(entry))
                    })
                    .map(|entry| Outcome::Running {
                        state: entry.state.clone(),
                    }),
            };
            let sender = sender.clone();
            scope.spawn(move || {
                let outcome = outcome.unwrap_or_else(|| probe(root, name, config));
                let _ = sender.send(Check {
                    server: name.clone(),
                    root: root.to_owned(),
                    outcome,
                });
            });
        }
    });
    drop(sender);
    let mut checks: Vec<_> = receiver.into_iter().collect();
    checks.sort_by(|left, right| left.server.cmp(&right.server));
    checks
}

fn rustup_fix(stderr: &str) -> Option<String> {
    stderr.lines().find_map(|line| {
        let (_, rest) = line.split_once("Unknown binary '")?;
        let (binary, rest) = rest.split_once("' in official toolchain '")?;
        let (toolchain, _) = rest.split_once('\'')?;
        let safe = |value: &str| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        };
        (safe(binary) && safe(toolchain))
            .then(|| format!("rustup component add {binary} --toolchain {toolchain}"))
    })
}

fn command_fix(root: &Path, name: &str, config: &LspServerConfig) -> String {
    let command = shlex::try_join(config.command.iter().map(String::as_str))
        .unwrap_or_else(|_| format!("{:?}", config.command));
    format!(
        "run `{command}` in {} to see the full error, then fix the install or remove [lsp.servers.{name}]",
        root.display()
    )
}

fn probe(root: &Path, name: &str, config: &LspServerConfig) -> Outcome {
    let deadline = Instant::now() + TIMEOUT;
    let (settings, mut server) = match super::Settings::new(root, config)
        .and_then(|settings| Ok((settings, server::spawn(root, config)?)))
    {
        Ok(started) => started,
        Err(error) => {
            let fix = if matches!(&error, LspErr::Io(error) if error.kind() == std::io::ErrorKind::NotFound)
            {
                format!(
                    "{} not found on PATH; install it or remove [lsp.servers.{name}]",
                    config.command[0]
                )
            } else {
                command_fix(root, name, config)
            };
            return Outcome::Failed {
                cause: CrashCause {
                    at_ms: crate::utils::time::unix_now_ms(),
                    exit_code: None,
                    signal: None,
                    stderr_tail: String::new(),
                    error: Some(error.to_string()),
                },
                fix,
            };
        }
    };
    let params = super::initialize_params(&settings);
    // The shared spawn always pipes these handles, and neither has been taken.
    let transport = super::transport::Transport::start(
        server.child.stdout.take().expect("piped stdout"),
        server.child.stdin.take().expect("piped stdin"),
        std::sync::Arc::new(std::sync::Mutex::new(settings)),
        |_| {},
        || {},
    );
    let result = match transport.request("initialize", params) {
        Ok((id, receiver)) => {
            let reply = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            transport.cancel(id);
            reply
        }
        Err(error) => Ok(Err(error)),
    };
    let outcome = match result {
        Ok(Ok(value)) => {
            transport.shutdown(Duration::from_millis(100));
            drop(transport);
            let exit_deadline = Instant::now() + Duration::from_millis(100);
            while Instant::now() < exit_deadline {
                if !matches!(server.child.try_wait(), Ok(None)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Outcome::Started {
                version: value["serverInfo"]["version"].as_str().map(str::to_owned),
            }
        }
        failure => {
            let timed_out = matches!(failure, Err(mpsc::RecvTimeoutError::Timeout));
            let error = match failure {
                Ok(Err(error)) => error.to_string(),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    format!("no initialize reply within {}s", TIMEOUT.as_secs())
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => "server closed".into(),
                Ok(Ok(_)) => unreachable!("successful initialize returned above"),
            };
            let cause = server.crash(Some(error));
            let fix =
                rustup_fix(&cause.stderr_tail).unwrap_or_else(|| command_fix(root, name, config));
            if timed_out && cause.exit_code.is_none() && cause.signal.is_none() {
                Outcome::TimedOut { cause, fix }
            } else {
                Outcome::Failed { cause, fix }
            }
        }
    };
    drop(server);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rustup_component_fix_matches_the_incident_only() {
        assert_eq!(
            rustup_fix(
                "error: Unknown binary 'rust-analyzer' in official toolchain '1.98.1-x86_64-unknown-linux-gnu'.\n"
            ),
            Some(
                "rustup component add rust-analyzer --toolchain 1.98.1-x86_64-unknown-linux-gnu"
                    .into()
            )
        );
        assert_eq!(rustup_fix("permission denied"), None);
    }

    #[test]
    fn startup_uses_live_entries_and_validates_each_selected_server() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("marker"), "").unwrap();
        let config: LspServerConfig = serde_json::from_value(serde_json::json!({
            "command": ["sh", "-c", "touch sentinel"], "extensions": ["rs"], "root-markers": ["marker"]
        })).unwrap();
        let mut invalid = config.clone();
        invalid.command.clear();
        let pid = std::process::id();
        let entry: Entry = serde_json::from_value(serde_json::json!({
            "root": root.path(), "server": "live", "nonce": "n", "broker_pid": pid,
            "broker_start_token": crate::proc::process_start_token(pid).unwrap(), "state": "ready", "started_at_ms": 0,
            "estimate_bytes": 0, "settings_hash": "h", "request_count": 0,
            "peak_rss_kb": 0, "leases": []
        }))
        .unwrap();
        let stale = Entry {
            server: "stale".into(),
            broker_start_token: "a reused pid".into(),
            ..entry.clone()
        };
        let mut probed = config.clone();
        probed.command = vec!["sh".into(), "-c".into(), "touch stale-probed".into()];
        let held_refusal = HeldItemRefusal::direct(
            crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "untrusted"),
            ItemState::New,
            None,
            None,
        );
        let checks = check_startup(
            root.path(),
            &BTreeMap::from([
                ("live".into(), config.clone()),
                ("invalid".into(), invalid),
                ("stale".into(), probed),
                ("untrusted".into(), config),
            ]),
            &BTreeMap::from([("untrusted".into(), held_refusal)]),
            &[entry, stale],
        );
        assert_eq!(checks.len(), 4);
        assert!(matches!(checks[0].outcome, Outcome::Invalid { .. }));
        assert!(matches!(
            checks[1].outcome,
            Outcome::Running {
                state: State::Ready
            }
        ));
        assert!(
            matches!(checks[2].outcome, Outcome::Failed { .. }),
            "{:?}",
            checks[2]
        );
        assert!(root.path().join("stale-probed").exists());
        assert!(
            matches!(
                &checks[3].outcome,
                Outcome::Held {
                    item,
                    state: ItemState::New,
                    fix,
                } if item == "lsp:untrusted" && fix == "run `rimz trust grant lsp:untrusted`"
            ),
            "{:?}",
            checks[3]
        );
        assert!(!root.path().join("sentinel").exists());
    }

    #[test]
    fn startup_timeouts_are_concurrent_and_reap_nonreading_servers() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("marker"), "").unwrap();
        let servers = (0..3)
            .map(|index| {
                let name = index.to_string();
                let config = serde_json::from_value(serde_json::json!({
                    "command": ["sh", "-c", format!("echo $$ > {name}.pid; exec sleep 30")],
                    "extensions": ["rs"], "root-markers": ["marker"],
                    "init-options": {"large": "x".repeat(128 * 1024)}
                }))
                .unwrap();
                (name, config)
            })
            .collect();
        let started = std::time::Instant::now();
        let checks = check_startup(root.path(), &servers, &BTreeMap::new(), &[]);
        assert_eq!(checks.len(), 3);
        assert!(started.elapsed() < std::time::Duration::from_secs(14));
        for check in checks {
            let Outcome::TimedOut { cause, .. } = &check.outcome else {
                panic!("{check:?}");
            };
            assert_eq!(
                cause.error.as_deref(),
                Some("no initialize reply within 10s")
            );
            let pid: u32 =
                std::fs::read_to_string(root.path().join(format!("{}.pid", check.server)))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
            assert_eq!(
                crate::proc::process_liveness(pid, None),
                crate::proc::ProcessLiveness::Dead
            );
        }
    }

    #[test]
    fn check_startup_unreadable_held_server_directs_to_fix_readability() {
        let root = tempfile::tempdir().unwrap();
        let held = BTreeMap::from([(
            "rust".to_owned(),
            HeldItemRefusal::direct(
                crate::trust::ItemId::new(crate::trust::ItemKind::Lsp, "rust"),
                ItemState::Unreadable,
                Some("cannot parse .rimz/config.toml".to_owned()),
                Some(root.path().to_path_buf()),
            ),
        )]);
        let checks = check_startup(root.path(), &BTreeMap::new(), &held, &[]);
        assert_eq!(checks.len(), 1);
        assert!(
            matches!(
                &checks[0].outcome,
                Outcome::Held {
                    item,
                    state: ItemState::Unreadable,
                    fix,
                } if item == "lsp:rust"
                    && fix == "fix readability, then run `rimz trust grant lsp:rust`"
            ),
            "{:?}",
            checks[0]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_sends_initialize_shutdown_and_exit_in_order() {
        use std::io::{BufRead, BufReader};

        struct HelperCleanup(PathBuf);
        impl Drop for HelperCleanup {
            fn drop(&mut self) {
                if let Ok(raw) = std::fs::read_to_string(&self.0)
                    && let Ok(pid) = raw.trim().parse::<i32>()
                {
                    let _ = nix::sys::signal::kill(
                        nix::unistd::Pid::from_raw(pid),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
            }
        }

        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("marker"), "").unwrap();
        let pid_path = root.path().join("helper.pid");
        let log_path = root.path().join("frames.log");
        let done_path = root.path().join("done");
        let _cleanup = HelperCleanup(pid_path.clone());
        let inner = r#"
echo $$ > "$1"
log=$2
done=$3
exec 2>/dev/null
cr=$(printf '\r')
read_frame() {
  len=
  while IFS= read -r line; do
    printf '%s\n' "$line" >> "$log"
    clean=${line%"$cr"}
    [ -z "$clean" ] && break
    case "$clean" in
      Content-Length:*) len=$(printf '%s' "${clean#Content-Length:}" | tr -dc '0-9') ;;
    esac
  done
  [ -n "$len" ] || return 1
  dd bs=1 count="$len" 2>/dev/null >> "$log"
}
reply() {
  printf 'Content-Length: %s\r\n\r\n%s' "${#1}" "$1"
}
read_frame && reply '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{},"serverInfo":{"version":"1.0"}}}'
read_frame && reply '{"jsonrpc":"2.0","id":2,"result":null}'
cat >> "$log"
: > "$done"
"#;
        let outer = r#"exec 3<&0; setsid sh -c "$1" sh "$2" "$3" "$4" <&3 3<&- & exec sleep 30 <&- >&- 3<&-"#;
        let config: LspServerConfig = serde_json::from_value(serde_json::json!({
            "command": [
                "sh",
                "-c",
                outer,
                "sh",
                inner,
                pid_path.to_str().unwrap(),
                log_path.to_str().unwrap(),
                done_path.to_str().unwrap()
            ],
            "extensions": ["rs"],
            "root-markers": ["marker"]
        }))
        .unwrap();
        let checks = check_startup(
            root.path(),
            &BTreeMap::from([("rust".into(), config)]),
            &BTreeMap::new(),
            &[],
        );
        assert_eq!(checks.len(), 1);
        assert!(
            matches!(
                &checks[0].outcome,
                Outcome::Started { version } if version.as_deref() == Some("1.0")
            ),
            "{:?}",
            checks[0]
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while !done_path.exists() {
            assert!(
                Instant::now() < deadline,
                "probe helper did not finish draining stdin"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut reader = BufReader::new(std::fs::File::open(&log_path).unwrap());
        let mut methods = Vec::new();
        while !reader.fill_buf().unwrap().is_empty() {
            let frame = crate::lsp::protocol::read_frame(&mut reader).unwrap();
            methods.push(frame["method"].as_str().unwrap().to_owned());
        }
        assert_eq!(methods, vec!["initialize", "shutdown", "exit"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn probe_gives_cooperative_server_time_to_exit_before_sigkill() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("marker"), "").unwrap();
        let marker = root.path().join("clean-exit");
        let script = r#"
marker=$1
cr=$(printf '\r')
read_frame() {
  len=
  while IFS= read -r line; do
    clean=${line%"$cr"}
    [ -z "$clean" ] && break
    case "$clean" in
      Content-Length:*) len=$(printf '%s' "${clean#Content-Length:}" | tr -dc '0-9') ;;
    esac
  done
  [ -n "$len" ] || return 1
  dd bs=1 count="$len" >/dev/null 2>&1
}
reply() {
  printf 'Content-Length: %s\r\n\r\n%s' "${#1}" "$1"
}
read_frame && reply '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{},"serverInfo":{"version":"2.0"}}}'
read_frame && reply '{"jsonrpc":"2.0","id":2,"result":null}'
sleep 0.03
read_frame
: > "$marker"
"#;
        let config: LspServerConfig = serde_json::from_value(serde_json::json!({
            "command": ["sh", "-c", script, "sh", marker.to_str().unwrap()],
            "extensions": ["rs"],
            "root-markers": ["marker"]
        }))
        .unwrap();
        let checks = check_startup(
            root.path(),
            &BTreeMap::from([("rust".into(), config)]),
            &BTreeMap::new(),
            &[],
        );
        assert_eq!(checks.len(), 1);
        assert!(
            matches!(
                &checks[0].outcome,
                Outcome::Started { version } if version.as_deref() == Some("2.0")
            ),
            "{:?}",
            checks[0]
        );
        assert!(
            marker.exists(),
            "cooperative server should finish processing exit before SIGKILL"
        );
    }
}
