use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use crate::agents::account::{AccountProbe, AccountProbeError};
use crate::agents::context::{AgentAccount, AgentRateLimits, RateLimitWindow, WindowSource};
use crate::agents::{AccountUsageProbe, AccountUsageSnapshot};
use crate::proc::{KillScope, pump_child};

const ARGS: [&str; 4] = ["-p", "/usage", "--output-format", "json"];
const DEADLINE: Duration = Duration::from_secs(10);
const REUSE: Duration = Duration::from_secs(60);
const SSH_SESSION_VAR: &str = "SSH_CONNECTION";
pub(super) const SSH_SESSION_VALUE: &str = "127.0.0.1 0 127.0.0.1 0";
const CREDENTIAL_FILE: &str = "antigravity-oauth-token";
const FIVE_HOURS_MINS: u32 = 300;
const WEEK_MINS: u32 = 7 * 24 * 60;
const SIGNED_OUT_ERRORS: [&str; 2] = [
    "authentication failed or timed out",
    "authentication expired. please log back in.",
];

type Reads<K, S = ()> = Mutex<BTreeMap<K, (Instant, S, Read)>>;
type ReadKey = (Option<PathBuf>, Option<String>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenStamp {
    Empty,
    Present(u64, Option<SystemTime>),
    Invalid,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MountState {
    Default,
    Directory(bool),
    Shared(bool, Result<bool, ()>),
}

type ReadState = (MountState, TokenStamp);
static READS: Reads<ReadKey, ReadState> = Mutex::new(BTreeMap::new());

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Read {
    Usage(Quota),
    ApiKey,
    LoggedOut,
    ForeignLogin,
    Failed(AccountProbeError),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Quota {
    Absent,
    Windows(AgentRateLimits),
    Invalid,
}

impl Read {
    pub(super) fn account(&self, credential_home: Option<&Path>) -> AccountProbe {
        match self {
            Self::Usage(_) => {
                let credential = credential_home.and_then(credential_email);
                AccountProbe::Found(AgentAccount {
                    metered: Some(true),
                    credentials_updated_at_ms: credential.as_ref().and_then(|(_, at)| *at),
                    account_id: credential.map(|(email, _)| email),
                    ..AgentAccount::default()
                })
            }
            Self::ApiKey => AccountProbe::Found(AgentAccount {
                plan: Some("API key".to_owned()),
                metered: Some(false),
                ..AgentAccount::default()
            }),
            Self::LoggedOut => AccountProbe::LoggedOut,
            Self::ForeignLogin => AccountProbe::Unavailable(AccountProbeError::SourceUnavailable),
            Self::Failed(cause) => AccountProbe::Unavailable(*cause),
        }
    }

    pub(super) fn usage(&self) -> AccountUsageProbe {
        match self {
            Self::Usage(Quota::Windows(rate_limits)) => AccountUsageProbe::Found {
                identity: Default::default(),
                snapshot: AccountUsageSnapshot {
                    rate_limits: Some(rate_limits.clone()),
                    ..Default::default()
                },
            },
            Self::Usage(Quota::Absent) | Self::ApiKey | Self::LoggedOut => {
                AccountUsageProbe::NoCredentials(Default::default())
            }
            Self::Usage(Quota::Invalid) | Self::ForeignLogin | Self::Failed(_) => {
                AccountUsageProbe::Failed(Default::default())
            }
        }
    }
}

pub(super) fn read(provider_home: Option<PathBuf>, login_env: &BTreeMap<String, String>) -> Read {
    if crate::agents::credits::oauth_usage_offline() {
        return Read::Failed(AccountProbeError::SourceUnavailable);
    }
    let login_home = login_env.get("HOME").map(String::as_str);
    let binary = crate::agents::locate_binary(&super::ANTIGRAVITY_DESCRIPTOR);
    let mount = super::session::account_mount(login_env);
    #[cfg(test)]
    if crate::proc::replay::is_active() && mount.is_none() {
        return run(binary, login_home, DEADLINE);
    }
    let mount_state = match &mount {
        None => MountState::Default,
        Some(super::session::AccountMount::Directory { source, .. }) => {
            MountState::Directory(source.is_dir())
        }
        Some(super::session::AccountMount::LoginFiles { account, target }) => MountState::Shared(
            account.is_dir(),
            token_file_len(&target.join(CREDENTIAL_FILE))
                .map(|len| len.unwrap_or(0) > 0)
                .map_err(drop),
        ),
    };
    let token = match &mount {
        Some(mount) => token_stamp(mount.account(), false),
        None => provider_home
            .as_deref()
            .map_or(TokenStamp::Empty, |home| token_stamp(home, true)),
    };
    let key = (provider_home, login_home.map(ToOwned::to_owned));
    read_with(
        &READS,
        key,
        (mount_state, token),
        Instant::now(),
        || match mount {
            None => run(binary, login_home, DEADLINE),
            Some(mount) => {
                let Some(binary) = binary else {
                    return Read::Failed(AccountProbeError::SpawnFailed);
                };
                let command = match &mount {
                    super::session::AccountMount::Directory { source, target } => {
                        mounted_command(source, target, binary, login_home)
                    }
                    super::session::AccountMount::LoginFiles { account, target } => {
                        match prepare_login_probe_command(account, target, binary, login_home) {
                            Ok(prepared) => prepared,
                            Err(cause) => return Read::Failed(cause),
                        }
                    }
                };
                own_login(run_command(command, DEADLINE), mount.account())
            }
        },
    )
}

fn token_stamp(home: &Path, follow_symlinks: bool) -> TokenStamp {
    let path = home.join(CREDENTIAL_FILE);
    let meta = if follow_symlinks {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    match meta {
        Ok(meta) if meta.is_file() && meta.len() > 0 => {
            TokenStamp::Present(meta.len(), meta.modified().ok())
        }
        Ok(meta) if meta.is_file() => TokenStamp::Empty,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => TokenStamp::Empty,
        Ok(_) | Err(_) => TokenStamp::Invalid,
    }
}

pub(super) fn own_login(read: Read, account: &Path) -> Read {
    match read {
        Read::Usage(_) | Read::ApiKey if !holds_credential(account) => Read::ForeignLogin,
        read => read,
    }
}

impl Read {
    pub(super) fn launch_refusal(&self) -> Option<&'static str> {
        match self {
            Self::LoggedOut => None,
            Self::ForeignLogin => Some(
                "agy found a login outside this account's directory (`GEMINI_API_KEY`, or the OS \
                 keyring every data directory shares), so it would run on another account",
            ),
            Self::Usage(_) | Self::ApiKey | Self::Failed(_) => Some(
                "RimZ could not confirm that agy's login is this account's: the directory holds \
                 no credential file and agy's read did not report it signed out, so it could \
                 run on another account",
            ),
        }
    }
}

fn token_file_len(path: &Path) -> Result<Option<u64>, AccountProbeError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta.len())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Ok(_) | Err(_) => Err(AccountProbeError::SourceUnavailable),
    }
}

pub(super) fn holds_credential(account: &Path) -> bool {
    token_file_len(&account.join(CREDENTIAL_FILE)).is_ok_and(|len| len.unwrap_or(0) > 0)
}

pub(super) fn read_with<K: Ord, S: PartialEq>(
    reads: &Reads<K, S>,
    key: K,
    state: S,
    now: Instant,
    run: impl FnOnce() -> Read,
) -> Read {
    {
        let reads = reads.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, cached_state, read)) = reads.get(&key)
            && *cached_state == state
            && now.saturating_duration_since(*at) < REUSE
        {
            return read.clone();
        }
    }
    let read = run();
    let mut reads = reads.lock().unwrap_or_else(PoisonError::into_inner);
    reads.retain(|_, (at, _, _)| now.saturating_duration_since(*at) < REUSE);
    if reads.get(&key).is_none_or(|(at, _, _)| *at <= now) {
        reads.insert(key, (now, state, read.clone()));
    }
    read
}

fn credential_email(provider_home: &Path) -> Option<(String, Option<u64>)> {
    #[derive(Deserialize)]
    struct Credential {
        id_token_email: Option<String>,
    }
    let path = provider_home.join(CREDENTIAL_FILE);
    let credential: Credential = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let email = credential
        .id_token_email
        .as_deref()
        .and_then(crate::agents::non_empty_trimmed)?;
    Some((email, crate::agents::account::file_mtime_ms(&path)))
}

pub(super) fn run(binary: Option<PathBuf>, login_home: Option<&str>, deadline: Duration) -> Read {
    let Some(binary) = binary else {
        return Read::Failed(AccountProbeError::SpawnFailed);
    };
    run_command(command(binary, login_home), deadline)
}

fn run_command(mut command: Command, deadline: Duration) -> Read {
    let observed_at = crate::agents::account::probe_now();
    #[cfg(test)]
    if let Some(captured) = crate::proc::replay::try_capture(&command) {
        return match captured {
            Ok(output) if output.timed_out => Read::Failed(AccountProbeError::TimedOut),
            Ok(output) => classify(output.status.code(), &output.stdout, observed_at),
            Err(_) => Read::Failed(AccountProbeError::SpawnFailed),
        };
    }
    crate::proc::testkit::count_spawn();
    let Ok(child) = command.spawn() else {
        return Read::Failed(AccountProbeError::SpawnFailed);
    };
    let Ok(output) = pump_child(
        child,
        Some(b"\n"),
        Instant::now() + deadline,
        KillScope::Group,
    ) else {
        return Read::Failed(AccountProbeError::ReadFailed);
    };
    if output.timed_out {
        return Read::Failed(AccountProbeError::TimedOut);
    }
    classify(output.status.code(), &output.stdout, observed_at)
}

pub(super) fn command(binary: PathBuf, login_home: Option<&str>) -> Command {
    let mut command = base_command(binary, login_home);
    command.args(ARGS);
    crate::child_process::new_session(&mut command);
    command
}

pub(super) fn mounted_command(
    source: &Path,
    target: &Path,
    binary: PathBuf,
    login_home: Option<&str>,
) -> Command {
    bwrap_command(
        &[(source.to_path_buf(), target.to_path_buf())],
        binary,
        login_home,
    )
}

pub(super) fn prepare_login_probe_command(
    account: &Path,
    target: &Path,
    binary: PathBuf,
    login_home: Option<&str>,
) -> Result<Command, AccountProbeError> {
    use crate::agents::capabilities::LaunchCapability as _;

    if !account.is_dir() {
        return Err(AccountProbeError::SourceUnavailable);
    }
    let target_token = target.join(CREDENTIAL_FILE);
    let target_exists = token_file_len(&target_token)?.is_some();
    let account_token = account.join(CREDENTIAL_FILE);
    let account_len = token_file_len(&account_token)?;
    if !target_exists && account_len.unwrap_or(0) == 0 {
        return Ok(command(binary, login_home));
    }
    if !target_exists {
        crate::agents::create_empty_provider_file(&target_token)
            .map_err(|_| AccountProbeError::SourceUnavailable)?;
    }
    if account_len.is_none() {
        crate::agents::create_empty_provider_file(&account_token)
            .map_err(|_| AccountProbeError::SourceUnavailable)?;
    }
    let binds = super::AntigravityAdapter.mounted_login_binds(account, target);
    Ok(bwrap_command(&binds, binary, login_home))
}

fn bwrap_command(
    binds: &[(PathBuf, PathBuf)],
    binary: PathBuf,
    login_home: Option<&str>,
) -> Command {
    let mut command = base_command(PathBuf::from("bwrap"), login_home);
    command
        .process_group(0)
        .args(["--dev-bind", "/", "/", "--die-with-parent", "--new-session"]);
    for (source, target) in binds {
        command.arg("--bind").args([source, target]);
    }
    command.arg("--").arg(binary).args(ARGS);
    command
}

fn base_command(program: PathBuf, login_home: Option<&str>) -> Command {
    let mut command = crate::child_process::command(program);
    command
        .env(SSH_SESSION_VAR, SSH_SESSION_VALUE)
        .env_remove(crate::mcp::launch_env::ENV_SERVE)
        .env_remove(crate::mcp::launch_env::ENV_CWD)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = login_home {
        command.env("HOME", home);
    }
    command
}

#[derive(Deserialize)]
struct Envelope {
    status: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    command: Option<CommandResult>,
}

#[derive(Deserialize)]
struct CommandResult {
    name: String,
    #[serde(default)]
    data: Option<Value>,
}

#[derive(Default, Deserialize)]
struct UsageData {
    #[serde(default)]
    groups: Vec<BucketGroup>,
}

#[derive(Deserialize)]
struct BucketGroup {
    #[serde(default)]
    buckets: Vec<Value>,
}

#[derive(Deserialize)]
struct Bucket {
    #[serde(default)]
    disabled: bool,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
}

pub(super) fn classify(code: Option<i32>, stdout: &[u8], observed_at: Timestamp) -> Read {
    let envelope = serde_json::from_slice::<Envelope>(stdout).ok();
    if let Some(envelope) = &envelope
        && envelope.status == "ERROR"
    {
        let error = envelope.error.as_deref().unwrap_or_default();
        if error.contains("not available with a Gemini API key") {
            return Read::ApiKey;
        }
        let normalized = error.trim().to_ascii_lowercase();
        return if code == Some(1) && SIGNED_OUT_ERRORS.contains(&normalized.as_str()) {
            Read::LoggedOut
        } else {
            Read::Failed(AccountProbeError::SourceUnavailable)
        };
    }
    if code != Some(0) {
        return Read::Failed(AccountProbeError::ExitNonZero(code));
    }
    match envelope {
        Some(Envelope {
            status,
            command: Some(command),
            ..
        }) if status == "SUCCESS" && command.name == "usage" => {
            Read::Usage(fold(command.data, observed_at))
        }
        _ => Read::Failed(AccountProbeError::UnparseableOutput),
    }
}

#[derive(Clone, Debug)]
struct UsableBucket {
    remaining: f64,
    reset: Timestamp,
}

#[derive(Default)]
struct PeriodBuckets {
    recognized: bool,
    usable: Vec<UsableBucket>,
    just_reset: bool,
}

fn fold(data: Option<Value>, observed_at: Timestamp) -> Quota {
    let data = match data.filter(|data| !data.is_null()) {
        None => UsageData::default(),
        Some(data) => match serde_json::from_value::<UsageData>(data) {
            Ok(data) => data,
            Err(_) => return Quota::Invalid,
        },
    };
    let buckets: Vec<Value> = data
        .groups
        .into_iter()
        .flat_map(|group| group.buckets)
        .collect();
    if buckets.is_empty() {
        return Quota::Absent;
    }
    let gemini = buckets.iter().filter_map(|bucket| {
        let period = gemini_period(bucket.get("id")?.as_str()?)?;
        Some((period, bucket))
    });
    rate_limits(gemini, observed_at, WindowSource::Authoritative)
        .map_or(Quota::Invalid, Quota::Windows)
}

pub(super) fn statusline_windows(quota: &Value, observed_at: Timestamp) -> Option<AgentRateLimits> {
    let Value::Object(quota) = quota else {
        return None;
    };
    let gemini = quota
        .iter()
        .filter_map(|(id, bucket)| Some((gemini_period(id)?, bucket)));
    rate_limits(gemini, observed_at, WindowSource::BestEffort)
}

fn gemini_period(id: &str) -> Option<Period> {
    match id.trim().strip_prefix("gemini-")? {
        "5h" => Some(Period::FiveHours),
        "weekly" => Some(Period::Week),
        _ => None,
    }
}

fn rate_limits<'a>(
    buckets: impl Iterator<Item = (Period, &'a Value)>,
    observed_at: Timestamp,
    source: WindowSource,
) -> Option<AgentRateLimits> {
    let mut periods = [PeriodBuckets::default(), PeriodBuckets::default()];
    for (period, bucket) in buckets {
        let bucket = Bucket::deserialize(bucket).ok()?;
        let period_buckets = &mut periods[period as usize];
        period_buckets.recognized = true;
        if bucket.disabled {
            continue;
        }
        let Some(remaining) = bucket.remaining_fraction else {
            continue;
        };
        if !remaining.is_finite() || !(0.0..=1.0).contains(&remaining) {
            return None;
        }
        let reset = bucket
            .reset_time
            .as_deref()
            .and_then(|value| value.parse::<Timestamp>().ok())?;
        if reset <= observed_at {
            period_buckets.just_reset = true;
            continue;
        }
        period_buckets
            .usable
            .push(UsableBucket { remaining, reset });
    }

    let mut windows = Vec::new();
    for period in [Period::FiveHours, Period::Week] {
        let buckets = &mut periods[period as usize];
        if !buckets.recognized {
            continue;
        }
        buckets.usable.sort_by(compare_buckets);
        let (used_percentage, resets_at) = buckets.usable.first().map_or_else(
            || {
                if source.is_authoritative() && buckets.just_reset {
                    (Some(0), None)
                } else {
                    (None, None)
                }
            },
            |bucket| (Some(used_percentage(bucket.remaining)), Some(bucket.reset)),
        );
        windows.push(RateLimitWindow {
            scope: None,
            used_percentage,
            amount: None,
            resets_at,
            duration_mins: Some(period.duration_mins()),
            observed_at: Some(observed_at),
            source,
            lifted: false,
            fixed_period: false,
        });
    }
    (!windows.is_empty()).then_some(AgentRateLimits { windows })
}

#[derive(Clone, Copy)]
enum Period {
    FiveHours = 0,
    Week = 1,
}

impl Period {
    const fn duration_mins(self) -> u32 {
        match self {
            Self::FiveHours => FIVE_HOURS_MINS,
            Self::Week => WEEK_MINS,
        }
    }
}

fn compare_buckets(left: &UsableBucket, right: &UsableBucket) -> Ordering {
    left.remaining
        .total_cmp(&right.remaining)
        .then_with(|| right.reset.cmp(&left.reset))
}

fn used_percentage(remaining: f64) -> u8 {
    if remaining == 0.0 {
        return 100;
    }
    ((1.0 - remaining) * 100.0).round().clamp(0.0, 99.0) as u8
}
