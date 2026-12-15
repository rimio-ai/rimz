use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};

use crate::ids::{AgentKind, AgentSessionId};
use crate::utils::time::parse_compact_duration;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct LoopConfig {
    #[serde(
        rename = "default-timeout",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_default_timeout"
    )]
    pub default_timeout: Option<String>,
    pub tasks: Tasks,
    #[serde(skip)]
    pub skipped_tasks: Tasks,
}

impl LoopConfig {
    pub(crate) fn load_lenient() -> Self {
        Self::load_lenient_from(&super::MachineConfig::loop_path())
    }

    fn load_lenient_from(path: &Path) -> Self {
        super::read_file_lenient(
            (path.to_path_buf(), crate::utils::env::var_os("HOME")),
            path,
            &super::LOOP_MEMO,
            super::parse_loop_text_collecting,
        )
        .as_ref()
        .clone()
    }

    pub fn is_empty(&self) -> bool {
        self.default_timeout.is_none() && self.tasks.0.is_empty()
    }
}

fn deserialize_default_timeout<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    if let Some(value) = raw.as_deref() {
        let duration = parse_compact_duration(value).map_err(D::Error::custom)?;
        if duration.is_zero() {
            return Err(D::Error::custom("must be greater than zero"));
        }
    }
    Ok(raw)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OverlapPolicy {
    #[default]
    Skip,
    Coalesce,
    Queue,
    Replace,
    Allow,
}

impl OverlapPolicy {
    pub const fn retains_triggers(self) -> bool {
        !matches!(self, Self::Skip | Self::Allow)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Tasks(pub BTreeMap<String, TaskEntry>);

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LaunchKind {
    #[default]
    Shell,
    Workflow,
    Agent,
    Team,
}

impl LaunchKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Workflow => "workflow",
            Self::Agent => "agent",
            Self::Team => "team",
        }
    }

    pub const fn timeout_bound(self) -> &'static str {
        match self {
            Self::Shell => "the task's `timeout` bounds its command",
            Self::Workflow => "a workflow task's run takes `--timeout` in its arguments after `--`",
            Self::Agent => "an agent task takes `--timeout` in its arguments after `--`",
            Self::Team => "a team task takes `--timeout` in its arguments after `--`",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(remote = "Self", default, deny_unknown_fields)]
pub struct TaskEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<LaunchKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(rename = "each-worktree", skip_serializing_if = "std::ops::Not::not")]
    pub each_worktree: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<TaskTarget>,
    #[serde(rename = "wait-meta", skip_serializing_if = "Option::is_none")]
    pub wait_meta: Option<WaitMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team: Option<crate::ids::TeamInstanceId>,
    #[serde(rename = "loop-task", skip_serializing_if = "Option::is_none")]
    pub loop_task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(rename = "max-strikes", skip_serializing_if = "Option::is_none")]
    pub max_strikes: Option<u32>,
    #[serde(rename = "once-per-checkout", skip_serializing_if = "Option::is_none")]
    pub once_per_checkout: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on: Option<CheckOn>,
    pub root: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<Vec<String>>,
    #[serde(rename = "for", skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    #[serde(rename = "match", skip_serializing_if = "Option::is_none")]
    pub matches: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch: Option<WatchSpec>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub repeat: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadline: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<Timestamp>,
    #[serde(rename = "fire-at", skip_serializing_if = "Option::is_none")]
    pub fire_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<crate::ids::AgentKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<crate::ids::LoginName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlap: Option<OverlapPolicy>,
    #[serde(rename = "overlap-limit", skip_serializing_if = "Option::is_none")]
    pub overlap_limit: Option<usize>,
    #[serde(rename = "booked-by", skip_serializing_if = "Vec::is_empty")]
    pub booked_by: Vec<crate::agents::LaunchedBy>,
    #[serde(rename = "booked-tier", skip_serializing_if = "is_not_machine_tier")]
    pub booked_tier: Option<crate::agents::WorkflowTier>,
    #[serde(skip)]
    pub refused: Option<RefusedRow>,
}

fn is_not_machine_tier(tier: &Option<crate::agents::WorkflowTier>) -> bool {
    !matches!(tier, Some(crate::agents::WorkflowTier::Machine))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedRow {
    pub raw: serde_json::Value,
    pub detail: String,
}

impl<'de> Deserialize<'de> for TaskEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(deserializer)?;
        let decoded = match raw.get("every").and_then(|_| removed_task_key("every")) {
            Some(detail) => Err(detail.to_owned()),
            None => TaskEntry::deserialize(&raw).map_err(|error| error.to_string()),
        };
        let decoded = decoded.and_then(|entry| {
            let binding = entry.team.is_some()
                && entry.kind.is_none()
                && entry.target.is_none()
                && entry.args.is_empty();
            let unbound_signal = !binding && (entry.signal.is_some() || entry.matches.is_some());
            if unbound_signal {
                return Err(SIGNAL_REMOVED.to_owned());
            }
            if launch_args_carry_fresh(&entry) {
                return Err(FRESH_ARG_REMOVED.to_owned());
            }
            Ok(entry)
        });
        Ok(decoded.unwrap_or_else(|detail| {
            let root = raw
                .get("root")
                .and_then(serde_json::Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_default();
            TaskEntry {
                root,
                refused: Some(RefusedRow { detail, raw }),
                ..TaskEntry::default()
            }
        }))
    }
}

const FRESH_ARG_REMOVED: &str = "`args` carries `--fresh`; use `--existing` instead";

fn launch_args_carry_fresh(entry: &TaskEntry) -> bool {
    let Some(kind) = entry.launch_kind() else {
        return false;
    };
    if !matches!(kind, LaunchKind::Agent | LaunchKind::Team) {
        return false;
    }
    if kind == LaunchKind::Agent && entry.target.as_deref() == Some("resume") {
        return false;
    }
    let mut args = entry.args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if kind == LaunchKind::Agent && arg == "--prompt" {
            let _ = args.next();
            continue;
        }
        if arg == "--fresh" || arg.starts_with("--fresh=") {
            return true;
        }
    }
    false
}

const SIGNAL_REMOVED: &str = "a task no longer fires on `signal`: fire on a state with `when`, or \
                              have a workflow `subscribe` to the signal";

pub(crate) fn removed_task_key(key: &str) -> Option<&'static str> {
    match key {
        "every" => Some(
            "a task no longer fires on `every`: write the interval as a `cron` expression \
             (`*/30 * * * *` for every 30 minutes)",
        ),
        "in" => Some("a task no longer fires on `in`: write the delay as `rimz loop add --at`"),
        "signal" | "match" => Some(SIGNAL_REMOVED),
        _ => None,
    }
}

impl Serialize for TaskEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.refused {
            Some(refused) => refused.raw.serialize(serializer),
            None => TaskEntry::serialize(self, serializer),
        }
    }
}

impl TaskEntry {
    pub fn launch_kind(&self) -> Option<LaunchKind> {
        if self.wait.is_some() {
            return None;
        }
        Some(self.kind.unwrap_or_default())
    }

    pub fn dedupes_checkout(&self) -> bool {
        self.once_per_checkout.unwrap_or(false)
    }

    pub fn allows_repo(&self) -> bool {
        self.booked_tier
            .is_none_or(crate::agents::WorkflowTier::allows_repo)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct WaitMeta {
    pub armed_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_until: Option<Timestamp>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum WatchSpec {
    Command(String),
}

fn shell_command_preview(command: &str) -> std::borrow::Cow<'_, str> {
    if command.chars().count() <= 120 {
        return std::borrow::Cow::Borrowed(command);
    }
    let Some(start) = redirect_clause(command) else {
        return crate::theme::fmt::command_preview(command);
    };
    let prefix = command[..start].trim_end();
    let suffix = &command[start..];
    if prefix.is_empty() {
        return std::borrow::Cow::Borrowed(suffix);
    }
    let budget = 120_usize.saturating_sub(suffix.chars().count() + 1).max(3);
    let count = prefix.chars().count();
    if count <= budget {
        return std::borrow::Cow::Owned(format!("{prefix} {suffix}"));
    }
    let head = 60
        .min(count.saturating_sub(3))
        .min(budget.saturating_sub(1));
    let tail = budget.saturating_sub(head + 1);
    let head = prefix.chars().take(head).collect::<String>();
    let tail = prefix.chars().skip(count - tail).collect::<String>();
    std::borrow::Cow::Owned(format!("{head}…{tail} {suffix}"))
}

fn redirect_clause(command: &str) -> Option<usize> {
    let mut operators = Vec::new();
    let mut quote = None;
    let mut escaped = false;
    let mut word_start = 0;
    let mut redirect_amp = None;
    let mut chars = command.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(delimiter) = quote {
            if ch == delimiter {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '#' if index == word_start => return None,
            '>' => {
                let start = if let Some(amp) = redirect_amp.take().filter(|amp| *amp + 1 == index) {
                    amp
                } else if !command[word_start..index].is_empty()
                    && command[word_start..index]
                        .bytes()
                        .all(|byte| byte.is_ascii_digit())
                {
                    word_start
                } else {
                    index
                };
                let rest = &command[index..];
                let (length, target) = if rest.starts_with(">&1") {
                    (3, false)
                } else if rest.starts_with(">>") || rest.starts_with(">|") {
                    (2, true)
                } else {
                    (1, true)
                };
                let end = index + length;
                operators.push((start, end, target));
                while chars.next_if(|(next, _)| *next < end).is_some() {}
                word_start = end;
            }
            '&' if chars.peek().is_some_and(|(_, next)| *next == '>') => {
                redirect_amp = Some(index);
            }
            ';' | '|' | '&' | '<' | '(' | ')' | '\n' => {
                operators.clear();
                word_start = index + ch.len_utf8();
            }
            ch if ch.is_whitespace() => word_start = index + ch.len_utf8(),
            _ => {}
        }
    }
    let mut end = command.len();
    let mut start = None;
    for (operator, after, target) in operators.into_iter().rev() {
        let words = shlex::split(&command[after..end])?;
        if words.len() != usize::from(target) {
            break;
        }
        start = Some(operator);
        end = operator;
    }
    start
}

impl WatchSpec {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Command(_) => "shell",
        }
    }

    pub fn subject(&self) -> String {
        match self {
            Self::Command(command) => shell_command_preview(command).into_owned(),
        }
    }

    pub fn describe(&self) -> String {
        format!("{}: {}", self.kind(), self.subject())
    }

    pub(crate) fn headline(&self) -> String {
        match self {
            Self::Command(command) => format!("waited on `{}`", shell_command_preview(command)),
        }
    }
}

impl TaskEntry {
    pub fn resolved_root(&self) -> PathBuf {
        resolve_root_with(&self.root, home_dir())
    }

    pub fn root_problem(&self) -> Option<String> {
        if has_absolute_task_root(&self.root) {
            return None;
        }
        Some(if self.root.as_os_str().is_empty() {
            "no `root`".to_owned()
        } else {
            format!("relative `root` `{}`", self.root.display())
        })
    }

    pub(super) fn root_warning(&self, name: &str, path: &Path) -> Option<String> {
        let problem = self.root_problem()?;
        Some(format!(
            "loop task `{name}` in {} has {problem}; the task does not run; set `root` to an absolute path, or remove it with `rimz loop remove {name}`",
            path.display(),
        ))
    }

    pub fn run_dir(&self) -> PathBuf {
        self.dir
            .as_deref()
            .map(|dir| resolve_root_with(dir, home_dir()))
            .unwrap_or_else(|| self.resolved_root())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct TaskTarget {
    pub kind: AgentKind,
    pub session: AgentSessionId,
    pub handle: String,
}

impl Default for TaskTarget {
    fn default() -> Self {
        Self {
            kind: crate::ids::AgentKind::new_unchecked(""),
            session: crate::ids::AgentSessionId::from(""),
            handle: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CheckOn {
    #[default]
    Fail,
    Success,
    Any,
}

pub fn has_absolute_task_root(root: &Path) -> bool {
    expand_root_with(root, home_dir()).is_absolute()
}

fn resolve_root_with(root: &Path, home: PathBuf) -> PathBuf {
    let expanded = expand_root_with(root, home);
    expanded.canonicalize().unwrap_or(expanded)
}

fn expand_root_with(root: &Path, home: PathBuf) -> PathBuf {
    let raw = root.to_string_lossy();
    if raw == "~" {
        home
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        root.to_path_buf()
    }
}

fn home_dir() -> PathBuf {
    crate::utils::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

#[cfg(test)]
#[path = "loop_tests.rs"]
mod tests;
