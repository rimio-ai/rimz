//! Shared CLI version probing for agent adapters.
//!
//! Adapter-specific transports (statusline, app-server context, account files)
//! report a version per live session. This module is the cheap out-of-band
//! source: run `<binary> --version`, capture both streams, and parse the
//! conventional leading version token where a caller needs ordering. Where
//! several sources disagree, `newest_version` picks the one to show.
//! Agent CLI releases have disagreed on the stream, so the probe reads both.
//! Successful output is reused per invoked `PATH` entry and the stamp of the
//! file it reaches for this process; failures remain retryable and changed
//! binaries are reprobed. A version-manager shim whose file never changes
//! (`mise use`, `volta pin`) keeps its first answer until the process exits.
//! The cache lock never spans a subprocess, so concurrent cold probes can race.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::process::Stdio;
use std::str::FromStr;
use std::sync::{LazyLock, Mutex};

use crate::disk::parse_cache::{FileStamp, StampedPath};

static VERSION_OUTPUTS: LazyLock<Mutex<HashMap<StampedPath, (String, String)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// A simple three-part CLI version. Agent CLIs do not need semver metadata for
/// RimZ's gates; ordered numeric major/minor/patch is the contract.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct CliVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl CliVersion {
    pub(super) const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

impl std::fmt::Display for CliVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VersionParseErr {
    #[error("missing version token")]
    Empty,
    #[error("expected two or three numeric dot-separated version segments")]
    SegmentCount,
    #[error("version segment `{segment}` is not a number")]
    Number { segment: String },
}

impl FromStr for CliVersion {
    type Err = VersionParseErr;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let token = input
            .split_whitespace()
            .next()
            .ok_or(VersionParseErr::Empty)?;
        let token = token.strip_prefix('v').unwrap_or(token);
        if token.is_empty() {
            return Err(VersionParseErr::Empty);
        }

        let parts = token.split('.').collect::<Vec<_>>();
        if !(2..=3).contains(&parts.len()) {
            return Err(VersionParseErr::SegmentCount);
        }
        let parse = |segment: &str| {
            segment.parse::<u64>().map_err(|_| VersionParseErr::Number {
                segment: segment.to_owned(),
            })
        };
        Ok(Self {
            major: parse(parts[0])?,
            minor: parse(parts[1])?,
            patch: parts.get(2).map_or(Ok(0), |segment| parse(segment))?,
        })
    }
}

/// The newest of several reported versions of one CLI, returned as written;
/// blank candidates are ignored. A string that parses as a [`CliVersion`]
/// outranks one that does not, the greater `CliVersion` wins, and the greater
/// string breaks what remains, so the answer never depends on input order.
pub(crate) fn newest_version<'a>(candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    candidates
        .into_iter()
        .filter(|candidate| !candidate.trim().is_empty())
        .max_by_key(|candidate| (candidate.parse::<CliVersion>().ok(), *candidate))
}

/// Run `<binary> --version` with captured stdio. Any failure is an absent
/// version, not account truth or a launch precondition on its own.
pub(super) fn probe_cli_version(binary: impl AsRef<OsStr>) -> Option<CliVersion> {
    probe_cli_version_with(binary, parse_conventional_cli_version)
}

/// Run `<binary> --version` and pass its two output streams to the adapter's
/// parser. Keeping the streams separate lets branded CLIs recognize their own
/// banner without scanning unrelated release or upgrade prose.
pub(super) fn probe_cli_version_with<T>(
    binary: impl AsRef<OsStr>,
    parse: impl FnOnce(&str, &str) -> Option<T>,
) -> Option<T> {
    let binary = binary.as_ref();
    // Keyed on the invoked path, not its symlink target: a multicall shim
    // (Volta, mise) dispatches on `argv[0]`, so its links are distinct tools.
    let identity = crate::utils::env::which(binary).ok().and_then(|path| {
        let stamp = FileStamp::from_metadata(&std::fs::metadata(&path).ok()?);
        Some(StampedPath { path, stamp })
    });
    // Sample replay answers the probe from captured output, which the host binary's cached streams
    // must not stand in for.
    #[cfg(test)]
    let identity = identity.filter(|_| !crate::proc::replay::is_active());
    if let Some((stdout, stderr)) = identity.as_ref().and_then(|identity| {
        VERSION_OUTPUTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(identity)
            .cloned()
    }) {
        return parse(&stdout, &stderr);
    }

    let mut command = crate::child_process::command(binary);
    command.arg("--version").stdin(Stdio::null());
    let output = crate::proc::run_bounded_output(
        &mut command,
        crate::agents::account::INFORMATIONAL_PROBE_TIMEOUT,
    )
    .ok()?;
    if output.timed_out || !output.status.success() {
        return None;
    }
    let streams = (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    );
    if let Some(identity) = identity {
        VERSION_OUTPUTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(identity, streams.clone());
    }
    parse(&streams.0, &streams.1)
}

/// Pick the version from a `--version` probe's two streams. Scan both for the
/// first parseable version token so older Pi releases that used stderr remain
/// compatible with current releases that use stdout.
pub(super) fn conventional_cli_version(stdout: &str, stderr: &str) -> Option<String> {
    parse_conventional_cli_version(stdout, stderr).map(|version| version.to_string())
}

fn parse_conventional_cli_version(stdout: &str, stderr: &str) -> Option<CliVersion> {
    stdout
        .split_whitespace()
        .chain(stderr.split_whitespace())
        .find_map(|token| token.parse::<CliVersion>().ok())
}

/// Run `<binary> --version` and parse the first full semver token (including
/// prerelease tags such as `0.2.2-rc.5`) across both streams.
pub(super) fn probe_semver_version(binary: impl AsRef<OsStr>) -> Option<semver::Version> {
    probe_cli_version_with(binary, parse_semver_version)
}

/// Pick the first full semver token across stdout and stderr, stripping a
/// leading `v` prefix when present.
fn parse_semver_version(stdout: &str, stderr: &str) -> Option<semver::Version> {
    stdout
        .split_whitespace()
        .chain(stderr.split_whitespace())
        .find_map(|token| {
            let trimmed = token.strip_prefix('v').unwrap_or(token);
            semver::Version::parse(trimmed).ok()
        })
}

#[derive(Debug, thiserror::Error)]
#[error(
    "{kind} {found} at {path} is older than {minimum}, the oldest release RimZ supports; {fix}"
)]
pub struct LaunchVersionErr {
    kind: &'static str,
    fix: Box<str>,
    path: std::path::PathBuf,
    found: CliVersion,
    minimum: CliVersion,
}

/// Check the resolved launch binary, abstaining when its version is unreadable.
pub fn check_launch_version_floor(
    adapter: &super::AgentDefinition,
    path: &std::path::Path,
) -> Result<(), LaunchVersionErr> {
    if adapter.min_version().is_none() {
        return Ok(());
    }
    let found = probe_cli_version(path);
    check_launch_version(adapter, path, found)
}

fn check_launch_version(
    adapter: &super::AgentDefinition,
    path: &std::path::Path,
    found: Option<CliVersion>,
) -> Result<(), LaunchVersionErr> {
    if let Some((minimum, found)) = adapter.min_version().zip(found)
        && found < minimum
    {
        return Err(LaunchVersionErr {
            kind: adapter.spec().kind,
            fix: adapter.version_upgrade_fix().map_or_else(
                || format!("upgrade {}", adapter.spec().display_name).into_boxed_str(),
                Into::into,
            ),
            path: path.to_owned(),
            found,
            minimum,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn successful_probe_reuses_streams_across_parsers_and_reprobes_changed_binary() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("stub");
        let log = dir.path().join("calls");
        let script = format!(
            "#!/bin/sh\necho probe >> '{}'\necho 'stub 1.2.3'\necho banner >&2\n",
            log.display()
        );
        std::fs::write(&binary, &script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        for _ in 0..2 {
            assert_eq!(probe_cli_version(&binary), Some(CliVersion::new(1, 2, 3)));
        }
        assert_eq!(
            probe_cli_version_with(&binary, |stdout, stderr| {
                assert_eq!(stderr, "banner\n");
                Some(format!("selected:{}", stdout.trim()))
            })
            .as_deref(),
            Some("selected:stub 1.2.3")
        );
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);

        std::fs::write(&binary, script.replace("1.2.3", "1.2.4") + "\n").unwrap();
        assert_eq!(probe_cli_version(&binary), Some(CliVersion::new(1, 2, 4)));
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_multicall_shims_keep_separate_versions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("shim");
        std::fs::write(&shim, "#!/bin/sh\necho \"$(basename \"$0\") 1.0.0\"\n").unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        std::os::unix::fs::symlink(&shim, &first).unwrap();
        std::os::unix::fs::symlink(&shim, &second).unwrap();

        let name = |path: &std::path::Path| {
            probe_cli_version_with(path, |stdout, _| {
                stdout.split(' ').next().map(str::to_owned)
            })
        };
        assert_eq!(name(&first).as_deref(), Some("first"));
        assert_eq!(name(&second).as_deref(), Some("second"));
    }

    #[cfg(unix)]
    #[test]
    fn failed_probe_is_retried() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("stub");
        let log = dir.path().join("calls");
        std::fs::write(
            &binary,
            format!(
                "#!/bin/sh\necho probe >> '{}'\necho 'stub 1.2.3'\nexit 1\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(probe_cli_version(&binary), None);
        assert_eq!(probe_cli_version(&binary), None);
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 2);
    }

    #[test]
    fn semver_probe_parses_and_orders_prerelease_versions() {
        let rc4 = parse_semver_version("0.2.2-rc.4\n", "").expect("rc.4");
        let rc5 = parse_semver_version("v0.2.2-rc.5\n", "").expect("rc.5");
        let release = parse_semver_version("", "dsh 0.2.2\n").expect("0.2.2");
        assert!(rc4 < rc5);
        assert!(rc5 < release);
        assert_eq!(parse_semver_version("no version here", ""), None);
    }

    #[test]
    fn qwen_version_floor_requires_seconds_hook_timeouts() {
        let agent = crate::agents::find_definition("qwen").unwrap();
        let path = std::path::Path::new("/opt/bin/qwen");
        let error = check_launch_version(agent, path, Some(CliVersion::new(0, 25, 0)))
            .expect_err("Qwen before 0.25.1 must refuse");
        assert_eq!(
            error.to_string(),
            "qwen 0.25.0 at /opt/bin/qwen is older than 0.25.1, the oldest release RimZ supports; run `npm install -g @qwen-code/qwen-code@latest`"
        );
        for found in [None, Some(CliVersion::new(0, 25, 1))] {
            assert!(check_launch_version(agent, path, found).is_ok());
        }
    }

    #[test]
    fn grok_version_floor_requires_unified_2_0_and_parses_unified_banner() {
        assert_eq!(
            conventional_cli_version("grok 2.0.6 (945b2101f8a1, public 1.0.97) [unified]\n", "")
                .as_deref(),
            Some("2.0.6")
        );
        let agent = crate::agents::find_definition("grok").unwrap();
        let path = std::path::Path::new("/opt/bin/grok");
        let error = check_launch_version(agent, path, Some(CliVersion::new(1, 0, 52)))
            .expect_err("Grok 1.0.x must refuse launch");
        assert_eq!(
            error.to_string(),
            "grok 1.0.52 at /opt/bin/grok is older than 2.0.0, the oldest release RimZ supports; run `grok update`"
        );
        for found in [
            None,
            Some(CliVersion::new(2, 0, 0)),
            Some(CliVersion::new(2, 0, 6)),
        ] {
            assert!(check_launch_version(agent, path, found).is_ok());
        }
    }

    #[test]
    fn opencode_version_floor_names_the_major_upgrade() {
        let agent = crate::agents::find_definition("opencode").unwrap();
        let path = std::path::Path::new("/opt/bin/opencode");
        let result = check_launch_version(agent, path, Some(CliVersion::new(1, 19, 0)));
        assert!(result.is_err(), "OpenCode 1 must refuse standalone launch");
        assert_eq!(
            result.unwrap_err().to_string(),
            "opencode 1.19.0 at /opt/bin/opencode is older than 2.0.0, the oldest release RimZ supports; run `opencode upgrade --major`"
        );
        for found in [
            None,
            Some(CliVersion::new(2, 0, 0)),
            Some(CliVersion::new(2, 0, 27)),
        ] {
            assert!(check_launch_version(agent, path, found).is_ok());
        }
    }

    #[test]
    fn launch_version_floor_refuses_only_known_old_versions() {
        let codex = crate::agents::find_definition("codex").unwrap();
        let path = std::path::Path::new("/opt/bin/codex");
        for raw in [None, Some("0.163.0"), Some("0.164.0"), Some("0.163.0-beta")] {
            assert!(check_launch_version(codex, path, raw.and_then(|v| v.parse().ok())).is_ok());
        }
        let error = check_launch_version(codex, path, Some(CliVersion::new(0, 162, 9)))
            .expect_err("old Codex must refuse");
        let message = error.to_string();
        assert!(message.contains("0.162.9"));
        assert!(message.contains("0.163.0"));
        assert!(message.contains("/opt/bin/codex"));
        assert!(message.contains("upgrade Codex"));
        assert!(message.contains("the oldest release RimZ supports"));
        let claude = crate::agents::find_definition("claude").unwrap();
        assert!(check_launch_version(claude, path, Some(CliVersion::new(0, 0, 1))).is_ok());
    }

    #[test]
    fn from_str_parses_leading_token_and_rejects_garbage() {
        assert_eq!(
            "2.1.173 (Claude Code)".parse::<CliVersion>(),
            Ok(CliVersion::new(2, 1, 173))
        );
        assert_eq!("v2.1".parse::<CliVersion>(), Ok(CliVersion::new(2, 1, 0)));

        assert_eq!("".parse::<CliVersion>(), Err(VersionParseErr::Empty));
        assert_eq!(
            "2".parse::<CliVersion>(),
            Err(VersionParseErr::SegmentCount)
        );
        assert!(matches!(
            "2.x.0".parse::<CliVersion>(),
            Err(VersionParseErr::Number { .. })
        ));
    }

    #[test]
    fn orders_numeric_segments() {
        assert!(CliVersion::new(2, 1, 51) < CliVersion::new(2, 1, 157));
        assert!(CliVersion::new(2, 1, 157) < CliVersion::new(2, 1, 173));
        assert!(CliVersion::new(2, 10, 0) > CliVersion::new(2, 9, 9));
    }

    #[test]
    fn picks_conventional_version_from_either_stream_and_abstains_on_raw_prose() {
        // Claude and Codex print `--version` to stdout; the first parseable token wins.
        assert_eq!(
            conventional_cli_version("2.1.173 (Claude Code)\n", "").as_deref(),
            Some("2.1.173")
        );
        assert_eq!(
            conventional_cli_version("codex-cli 0.139.0\n", "").as_deref(),
            Some("0.139.0")
        );
        // Older Pi releases printed `--version` to stderr; keep accepting it.
        assert_eq!(
            conventional_cli_version("", "0.78.1\n").as_deref(),
            Some("0.78.1")
        );
        assert_eq!(
            conventional_cli_version("1.0.0\n", "2.0.0\n").as_deref(),
            Some("1.0.0")
        );
        assert_eq!(conventional_cli_version("not a version", ""), None);
        assert_eq!(conventional_cli_version("", ""), None);
    }

    #[test]
    fn newest_version_is_order_independent_and_returned_as_written() {
        let both_orders = |a: &'static str, b: &'static str| {
            let forward = newest_version([a, b]);
            assert_eq!(forward, newest_version([b, a]), "{a} against {b}");
            forward
        };
        assert_eq!(both_orders("2.1.99", "2.1.100"), Some("2.1.100"));
        assert_eq!(both_orders("0.161.0-alpha.1", "0.160.1"), Some("0.160.1"));
        assert_eq!(both_orders("nightly", "canary"), Some("nightly"));
        assert_eq!(both_orders("v2.1", "2.1.0"), Some("v2.1"));
        assert_eq!(both_orders("", "  "), None);
        assert_eq!(
            newest_version(["", "v2.1.7 (Claude Code)", " "]),
            Some("v2.1.7 (Claude Code)")
        );
        assert_eq!(newest_version([]), None);
    }
}
