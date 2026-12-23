use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use tracing::warn;

use super::check::ProbeCheckStatus;
use crate::agents::account::{AccountProbe, AccountProbeError};
use crate::agents::spending::{CachedEntry, SpendCursor, SpendParse, SpendUpdate};
use crate::agents::{
    AccountUsageProbe, AccountUsageSnapshot, AgentAccount, AgentRateLimits, RateLimitWindow,
    TokenSplit,
};

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_STDOUT: u64 = 1024 * 1024;
const MAX_STDERR: u64 = 16 * 1024;

#[derive(Serialize)]
struct SpendRequest<'a> {
    file: &'a Path,
    cursor: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct SpendResponse {
    #[serde(default)]
    entries: Vec<ProbeSpendEntry>,
    #[serde(default)]
    cursor: Option<Value>,
    #[serde(default)]
    origin: Option<PathBuf>,
}

#[derive(Deserialize)]
struct ProbeSpendEntry {
    thread_id: Option<String>,
    timestamp: String,
    model: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    cost_usd: Option<f64>,
}

#[derive(Deserialize)]
struct AccountResponse {
    plan: Option<String>,
    account_id: Option<String>,
    #[serde(default)]
    logged_out: bool,
    rate_limit_windows: Option<Vec<RateLimitWindow>>,
}

impl AccountResponse {
    fn is_logged_out(&self) -> bool {
        self.logged_out
            || (self.plan.is_none()
                && self.account_id.is_none()
                && self.rate_limit_windows.is_none())
    }
}

pub(super) struct Probe<'a> {
    kind: &'a str,
    plugin_dir: &'a Path,
    argv: &'a [String],
}

impl<'a> Probe<'a> {
    pub(super) const fn new(kind: &'a str, plugin_dir: &'a Path, argv: &'a [String]) -> Self {
        Self {
            kind,
            plugin_dir,
            argv,
        }
    }

    pub(super) fn spend(&self, path: &Path, resume: Option<&SpendCursor>) -> SpendParse {
        let request = SpendRequest {
            file: path,
            cursor: resume.and_then(SpendCursor::state),
        };
        let Some(output) = self.run_json("spend", Some(&request)) else {
            return SpendParse {
                read_error: Some(std::io::ErrorKind::Other),
                ..SpendParse::default()
            };
        };
        let response: SpendResponse = match serde_json::from_slice(&output) {
            Ok(response) => response,
            Err(err) => {
                warn!(
                    kind = self.kind,
                    error = %err,
                    "agent plugin spend probe returned invalid JSON"
                );
                return SpendParse {
                    read_error: Some(std::io::ErrorKind::InvalidData),
                    ..SpendParse::default()
                };
            }
        };
        let entries = response
            .entries
            .into_iter()
            .filter_map(|entry| {
                let ts_secs = crate::agents::spending::iso_to_unix_secs(&entry.timestamp)?;
                let cost_usd = entry
                    .cost_usd
                    .filter(|cost| cost.is_finite())
                    .unwrap_or(0.0);
                let split = TokenSplit::new(
                    entry.input_tokens.unwrap_or(0),
                    entry.output_tokens.unwrap_or(0),
                )
                .cached(
                    entry.cache_write.unwrap_or(0),
                    entry.cache_read.unwrap_or(0),
                );
                Some(CachedEntry {
                    thread_id: entry.thread_id.map(String::into_boxed_str),
                    model: entry.model.as_deref().map(Into::into),
                    ..CachedEntry::new(ts_secs, cost_usd, &split)
                })
            })
            .collect();
        let offset = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        SpendParse {
            entries,
            origin: response.origin,
            cursor: match response.cursor {
                Some(state) => SpendCursor::with_state(offset, &state),
                None => SpendCursor::new(offset),
            },
            unknown_models: Default::default(),
            update: SpendUpdate::Extend,
            read_error: None,
        }
    }

    pub(super) fn account(&self) -> AccountProbe {
        let response = match self.account_response() {
            Ok(response) => response,
            Err(cause) => return AccountProbe::Unavailable(cause),
        };
        if response.is_logged_out() {
            return AccountProbe::LoggedOut;
        }
        AccountProbe::Found(AgentAccount {
            plan: response.plan,
            account_key: response.account_id.clone(),
            account_id: response.account_id,
            ..AgentAccount::default()
        })
    }

    pub(super) fn account_usage(&self) -> AccountUsageProbe {
        let observed_at = Timestamp::now();
        let Ok(response) = self.account_response() else {
            return AccountUsageProbe::Failed(Default::default());
        };
        let identity = crate::agents::AccountUsageIdentity {
            account_key: response.account_id.clone(),
            ..Default::default()
        };
        if response.is_logged_out() {
            return AccountUsageProbe::NoCredentials(identity);
        }
        AccountUsageProbe::Found {
            identity,
            snapshot: AccountUsageSnapshot {
                rate_limits: response
                    .rate_limit_windows
                    .map(|windows| AgentRateLimits { windows }.stamped_at(observed_at)),
                plan: response.plan,
                ..AccountUsageSnapshot::default()
            },
        }
    }

    pub(super) fn version(&self) -> Option<String> {
        self.run_json("version", None)
            .and_then(first_non_empty_line)
    }

    pub(super) fn check_spend(&self, path: &Path) -> ProbeCheckStatus {
        let request = SpendRequest {
            file: path,
            cursor: None,
        };
        let output = match self.run_json_diagnostic(Some(&request)) {
            Ok(output) => output,
            Err(error) => return ProbeCheckStatus::Failed(error.to_string()),
        };
        let response: SpendResponse = match serde_json::from_slice(&output) {
            Ok(response) => response,
            Err(error) => {
                return ProbeCheckStatus::Failed(format!("invalid JSON response: {error}"));
            }
        };
        if let Some(entry) = response
            .entries
            .iter()
            .find(|entry| crate::agents::spending::iso_to_unix_secs(&entry.timestamp).is_none())
        {
            return ProbeCheckStatus::Failed(format!(
                "entry timestamp is not RFC 3339: {}",
                entry.timestamp
            ));
        }
        ProbeCheckStatus::Passed(format!("{} entries", response.entries.len()))
    }

    pub(super) fn check_account(&self) -> ProbeCheckStatus {
        let output = match self.run_json_diagnostic(None) {
            Ok(output) => output,
            Err(error) => return ProbeCheckStatus::Failed(error.to_string()),
        };
        match serde_json::from_slice::<AccountResponse>(&output) {
            Ok(_) => ProbeCheckStatus::Passed("canonical account response".into()),
            Err(error) => ProbeCheckStatus::Failed(format!("invalid JSON response: {error}")),
        }
    }

    pub(super) fn check_version(&self) -> ProbeCheckStatus {
        let output = match self.run_json_diagnostic(None) {
            Ok(output) => output,
            Err(error) => return ProbeCheckStatus::Failed(error.to_string()),
        };
        match first_non_empty_line(output) {
            Some(version) => ProbeCheckStatus::Passed(version),
            None => ProbeCheckStatus::Failed("response has no non-empty UTF-8 line".into()),
        }
    }

    fn account_response(&self) -> Result<AccountResponse, AccountProbeError> {
        let output = self.run_json_diagnostic(None).map_err(|error| {
            warn!(kind = self.kind, error = %error, "agent plugin account probe failed");
            error.cause
        })?;
        match serde_json::from_slice(&output) {
            Ok(response) => Ok(response),
            Err(err) => {
                warn!(
                    kind = self.kind,
                    error = %err,
                    "agent plugin account probe returned invalid JSON"
                );
                Err(AccountProbeError::UnparseableOutput)
            }
        }
    }

    fn run_json(&self, probe: &str, request: Option<&SpendRequest<'_>>) -> Option<Vec<u8>> {
        match self.run_json_diagnostic(request) {
            Ok(output) => Some(output),
            Err(error) => {
                warn!(kind = self.kind, probe, error = %error, "agent plugin probe failed");
                None
            }
        }
    }

    fn run_json_diagnostic(
        &self,
        request: Option<&SpendRequest<'_>>,
    ) -> Result<Vec<u8>, ProbeFailure> {
        let Some(executable_arg) = self.argv.first() else {
            return Err(ProbeFailure {
                cause: AccountProbeError::SpawnFailed,
                detail: "probe command is empty".into(),
            });
        };
        let plugin_dir = resolve_dir(self.plugin_dir);
        let executable = resolve_executable(&plugin_dir, executable_arg);
        let mut command = crate::child_process::command(&executable);
        command
            .args(&self.argv[1..])
            .current_dir(&plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|error| ProbeFailure {
            cause: AccountProbeError::SpawnFailed,
            detail: format!("did not start: {error}"),
        })?;
        let mut stdin = child.stdin.take();
        let request_failed = request.is_some_and(|request| {
            let Some(stdin) = stdin.as_mut() else {
                return true;
            };
            serde_json::to_writer(&mut *stdin, request).is_err() || stdin.write_all(b"\n").is_err()
        });
        drop(stdin);
        if request_failed {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProbeFailure {
                cause: AccountProbeError::SourceUnavailable,
                detail: "request write failed".into(),
            });
        }
        let stdout = child.stdout.take().map(|pipe| drain(pipe, MAX_STDOUT));
        let stderr = child.stderr.take().map(|pipe| drain(pipe, MAX_STDERR));
        let deadline = Instant::now() + PROBE_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ProbeFailure {
                        cause: AccountProbeError::TimedOut,
                        detail: "timed out after 3 seconds".into(),
                    });
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ProbeFailure {
                        cause: AccountProbeError::SourceUnavailable,
                        detail: format!("wait failed: {err}"),
                    });
                }
            }
        };
        let stdout = join(stdout);
        let stderr = join(stderr);
        if !status.success() {
            return Err(ProbeFailure {
                cause: AccountProbeError::ExitNonZero(status.code()),
                detail: format!(
                    "exited with {status}: {}",
                    String::from_utf8_lossy(&stderr).trim()
                ),
            });
        }
        if stdout.len() as u64 > MAX_STDOUT {
            return Err(ProbeFailure {
                cause: AccountProbeError::UnparseableOutput,
                detail: "output exceeded 1 MiB".into(),
            });
        }
        Ok(stdout)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{detail}")]
struct ProbeFailure {
    cause: AccountProbeError,
    detail: String,
}

fn first_non_empty_line(output: Vec<u8>) -> Option<String> {
    String::from_utf8(output)
        .ok()?
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToOwned::to_owned)
}

pub(super) fn resolve_dir(path: &Path) -> PathBuf {
    crate::utils::env::absolute_path(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(super) fn resolve_executable(plugin_dir: &Path, executable: &str) -> PathBuf {
    let path = Path::new(executable);
    if path.components().count() > 1 {
        resolve_dir(&plugin_dir.join(path))
    } else {
        path.to_path_buf()
    }
}

fn drain(pipe: impl Read + Send + 'static, limit: u64) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut output = Vec::new();
        let _ = pipe.take(limit + 1).read_to_end(&mut output);
        output
    })
}

fn join(handle: Option<thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    #[test]
    #[cfg(unix)]
    fn account_usage_keeps_plugin_stamps_and_dates_missing_ones_before_spawn() {
        let dir = TempDir::new().unwrap();
        let argv = [
            "/bin/sh".into(),
            "-c".into(),
            concat!(
                "sleep 0.02\n",
                ": > spawned\n",
                "printf '%s' '{\"rate_limit_windows\":[",
                "{\"duration_mins\":300,\"observed_at\":\"2026-01-01T00:00:00Z\"},",
                "{\"duration_mins\":10080}]}'",
            )
            .into(),
        ];
        let AccountUsageProbe::Found { snapshot, .. } =
            Probe::new("testbot", dir.path(), &argv).account_usage()
        else {
            panic!("expected account probe windows");
        };
        let spawned_at = Timestamp::try_from(
            fs::metadata(dir.path().join("spawned"))
                .unwrap()
                .modified()
                .unwrap(),
        )
        .unwrap();
        let windows = snapshot.rate_limits.unwrap().windows;
        assert_eq!(
            windows[0].observed_at,
            Some("2026-01-01T00:00:00Z".parse().unwrap())
        );
        let stamp = windows[1]
            .observed_at
            .expect("fill an omitted plugin stamp");
        assert!(
            stamp <= spawned_at,
            "{stamp} is after spawn marker {spawned_at}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn account_probe_failure_causes() {
        use crate::agents::account::AccountProbeError;
        let dir = TempDir::new().unwrap();
        for (argv, expected) in [
            (vec!["./missing".into()], AccountProbeError::SpawnFailed),
            (
                vec!["/bin/sh".into(), "-c".into(), "exit 7".into()],
                AccountProbeError::ExitNonZero(Some(7)),
            ),
            (
                vec!["/bin/sh".into(), "-c".into(), "printf invalid".into()],
                AccountProbeError::UnparseableOutput,
            ),
            (
                vec!["/bin/sh".into(), "-c".into(), "exec sleep 10".into()],
                AccountProbeError::TimedOut,
            ),
        ] {
            let AccountProbe::Unavailable(cause) =
                Probe::new("testbot", dir.path(), &argv).account()
            else {
                panic!("failed probe must retain its cause");
            };
            assert_eq!(cause, expected);
        }
    }

    #[test]
    #[cfg(unix)]
    fn spend_probe_round_trips_opaque_cursor() {
        let dir = TempDir::new().unwrap();
        let probe = dir.path().join("spend");
        fs::write(
            &probe,
            "#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"entries\":[{\"timestamp\":\"2026-01-01T00:00:00Z\",\"cost_usd\":0.5}],\"cursor\":{\"line\":1}}'\n",
        )
        .unwrap();
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).unwrap();
        let transcript = dir.path().join("session.jsonl");
        fs::write(&transcript, "one\n").unwrap();
        let parsed =
            Probe::new("testbot", dir.path(), &["./spend".into()]).spend(&transcript, None);
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].cost_usd, 0.5);
        assert_eq!(parsed.cursor.offset, 4);
        assert_eq!(
            parsed.cursor.state_as::<Option<Value>>(),
            Some(serde_json::json!({ "line": 1 }))
        );
    }

    #[test]
    #[cfg(unix)]
    fn spend_probe_preserves_canonical_request_and_canonicalizes_reply() {
        let dir = TempDir::new().unwrap();
        let probe = dir.path().join("spend");
        fs::write(
            &probe,
            concat!(
                "#!/bin/sh\nIFS= read -r request\n",
                "case \"$request\" in\n",
                "  *'\"cursor\":{\"a\":1,\"z\":2}'*) ;;\n",
                "  *) exit 1 ;;\nesac\n",
                "printf '%s' '{\"cursor\": { \"z\": 2, \"a\": 1 }}'\n",
            ),
        )
        .unwrap();
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).unwrap();
        let transcript = dir.path().join("session.jsonl");
        fs::write(&transcript, "one\n").unwrap();
        let resume = SpendCursor::with_state(0, &serde_json::json!({"z":2,"a":1}));
        let parsed = Probe::new("testbot", dir.path(), &["./spend".into()])
            .spend(&transcript, Some(&resume));
        assert_eq!(
            serde_json::to_string(&parsed.cursor).unwrap(),
            r#"{"o":4,"s":{"a":1,"z":2}}"#
        );
    }

    #[test]
    #[cfg(unix)]
    fn spend_probe_distinguishes_unavailable_output_from_empty_spend() {
        let dir = TempDir::new().unwrap();
        let probe = dir.path().join("spend");
        let transcript = dir.path().join("session.jsonl");
        fs::write(&transcript, "").unwrap();
        for (script, error) in [
            ("printf '%s' '{}'", None),
            ("exit 1", Some(std::io::ErrorKind::Other)),
            (
                "printf '%s' 'invalid'",
                Some(std::io::ErrorKind::InvalidData),
            ),
        ] {
            fs::write(&probe, format!("#!/bin/sh\ncat >/dev/null\n{script}\n")).unwrap();
            fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).unwrap();
            let parsed =
                Probe::new("testbot", dir.path(), &["./spend".into()]).spend(&transcript, None);
            assert_eq!(parsed.read_error, error, "{script}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn account_probe_maps_identity_and_usage_windows() {
        let dir = TempDir::new().unwrap();
        let probe = dir.path().join("account");
        fs::write(
            &probe,
            "#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"plan\":\"pro\",\"account_id\":\"acct-1\",\"rate_limit_windows\":[{\"used_percentage\":42,\"duration_mins\":300,\"amount\":{\"used\":42,\"limit\":100}}]}'\n",
        )
        .unwrap();
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).unwrap();
        let argv = vec!["./account".to_owned()];
        let probe = Probe::new("testbot", dir.path(), &argv);
        let AccountProbe::Found(account) = probe.account() else {
            panic!("account probe should find login");
        };
        assert_eq!(account.plan.as_deref(), Some("pro"));
        assert_eq!(account.account_id.as_deref(), Some("acct-1"));
        assert_eq!(account.account_key.as_deref(), Some("acct-1"));

        let AccountUsageProbe::Found {
            snapshot: usage, ..
        } = probe.account_usage()
        else {
            panic!("account usage probe should find windows");
        };
        let window = usage.rate_limits.unwrap().windows.remove(0);
        assert_eq!(window.used_percentage, Some(42));
        assert_eq!(
            serde_json::to_value(window).unwrap()["amount"],
            serde_json::json!({"used": 42, "limit": 100})
        );
    }

    #[test]
    #[cfg(unix)]
    fn relative_plugin_dir_runs_bundle_probe_without_double_resolving() {
        let dir = TempDir::new().unwrap();
        let probes_dir = dir.path().join("probes");
        fs::create_dir(&probes_dir).unwrap();
        let version_probe = probes_dir.join("version");
        fs::write(&version_probe, "#!/bin/sh\nprintf '1.2.3\\n'\n").unwrap();
        fs::set_permissions(&version_probe, fs::Permissions::from_mode(0o755)).unwrap();

        let cwd = std::env::current_dir().unwrap();
        let up_depth = cwd
            .components()
            .filter(|component| matches!(component, std::path::Component::Normal(_)))
            .count();
        let mut rel_dir = PathBuf::new();
        for _ in 0..up_depth {
            rel_dir.push("..");
        }
        rel_dir.push(dir.path().strip_prefix("/").unwrap());
        assert!(!rel_dir.is_absolute());

        let argv = vec!["./probes/version".to_owned()];
        let probe = Probe::new("testbot", &rel_dir, &argv);
        assert_eq!(probe.version().as_deref(), Some("1.2.3"));
        assert!(resolve_executable(&rel_dir, "./probes/version").is_absolute());
    }
}
