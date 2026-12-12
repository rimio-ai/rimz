use std::fmt;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MuxName {
    Zellij,
    Tmux,
}

impl MuxName {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zellij => "zellij",
            Self::Tmux => "tmux",
        }
    }

    pub const fn other(self) -> Self {
        match self {
            Self::Zellij => Self::Tmux,
            Self::Tmux => Self::Zellij,
        }
    }
}

impl fmt::Display for MuxName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("unknown multiplexer `{0}`; expected `zellij` or `tmux`")]
pub struct UnknownMux(pub String);

impl FromStr for MuxName {
    type Err = UnknownMux;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "zellij" => Ok(Self::Zellij),
            "tmux" => Ok(Self::Tmux),
            other => Err(UnknownMux(other.to_owned())),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "mux", content = "id", rename_all = "snake_case")]
pub enum MuxClientId {
    Tmux(String),
    Zellij(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewKind {
    Tab,
    Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTier {
    Good,
    Degraded,
    Bad,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HoldKind {
    Capacity,
    CheckFailed,
    Queue,
    MachineCap,
    AutomationCap,
    Stagger,
    WorkflowLimit,
    StepLimit,
    Pressure,
    Memory,
    Disk,
    Store,
}

impl HoldKind {
    pub const fn needs_fix(self) -> bool {
        matches!(self, Self::CheckFailed | Self::Disk | Self::Store)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ViewId(String);

impl ViewId {
    pub fn new_unchecked(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ViewId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid {kind} `{value}`; expected {expected}")]
pub struct InvalidId {
    kind: &'static str,
    value: String,
    expected: &'static str,
}

impl InvalidId {
    fn new(kind: &'static str, value: &str, expected: &'static str) -> Self {
        Self {
            kind,
            value: value.to_owned(),
            expected,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkspaceId(String);

impl WorkspaceId {
    pub fn from_project_root(project_root: &Path) -> Self {
        debug_assert!(
            project_root.is_absolute(),
            "workspace identity needs an absolute project root, or unrelated projects share one store; got `{}`",
            project_root.display()
        );
        let mut hasher = Sha256::new();
        hasher.update(project_root.to_string_lossy().as_bytes());
        let hash = hex::encode(hasher.finalize());
        Self(format!("ws_{}", &hash[..24]))
    }

    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        let invalid =
            || InvalidId::new("workspace id", value, "`ws_` followed by 24 hex characters");
        let Some(hex) = value.strip_prefix("ws_") else {
            return Err(invalid());
        };
        if hex.len() != 24 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn hex(&self) -> &str {
        &self.0[3..]
    }
}

impl fmt::Display for WorkspaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for WorkspaceId {
    type Err = InvalidId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

pub(crate) const WORKSPACE_DIR_HEX_MIN: usize = 4;
const WORKSPACE_ID_HEX_LEN: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceDirName {
    name: String,
    hex_start: usize,
}

impl WorkspaceDirName {
    pub fn parse(value: &str) -> Option<Self> {
        let (slug, hex) = value.rsplit_once('-')?;
        let hex_ok = hex.len() >= WORKSPACE_DIR_HEX_MIN
            && hex.len() <= WORKSPACE_ID_HEX_LEN
            && hex.len() % 2 == 0
            && hex.chars().all(|c| c.is_ascii_hexdigit());
        let slug_ok = !slug.is_empty()
            && !slug.starts_with('-')
            && slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        (hex_ok && slug_ok).then(|| Self {
            name: value.to_owned(),
            hex_start: slug.len() + 1,
        })
    }

    pub(crate) fn mint(slug: &str, workspace_id: &WorkspaceId, hex_len: usize) -> Self {
        let hex_len = hex_len.clamp(WORKSPACE_DIR_HEX_MIN, WORKSPACE_ID_HEX_LEN) & !1;
        let slug = if slug.is_empty() { "root" } else { slug };
        Self {
            name: format!("{slug}-{}", &workspace_id.hex()[..hex_len]),
            hex_start: slug.len() + 1,
        }
    }

    pub(crate) fn fallback(workspace_id: &WorkspaceId) -> Self {
        Self::mint("ws", workspace_id, WORKSPACE_ID_HEX_LEN)
    }

    pub(crate) fn basename_slug(project_root: &Path, max: usize) -> String {
        let basename = project_root
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default();
        let mut slug = String::new();
        for c in basename.chars() {
            let c = if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            };
            if !(c == '-' && slug.ends_with('-')) {
                slug.push(c);
            }
        }
        let slug: String = slug.trim_matches('-').chars().take(max).collect();
        let slug = slug.trim_matches('-');
        if slug.is_empty() {
            "root".to_owned()
        } else {
            slug.to_owned()
        }
    }

    pub(crate) fn may_name(&self, workspace_id: &WorkspaceId) -> bool {
        workspace_id.hex().starts_with(self.hex())
    }

    pub fn as_str(&self) -> &str {
        &self.name
    }

    pub(crate) fn hex(&self) -> &str {
        &self.name[self.hex_start..]
    }
}

impl fmt::Display for WorkspaceDirName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TeamInstanceId {
    team: String,
    lane: Option<LaneName>,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid team instance `{0}`; expected team#channel")]
pub struct InvalidTeamInstanceId(String);

impl TeamInstanceId {
    const EXTERNAL: &'static str = "external";

    pub fn new(team: &str, lane: Option<LaneName>) -> Result<Self, InvalidTeamInstanceId> {
        if team.is_empty() || team.contains('#') || team.chars().any(char::is_whitespace) {
            let lane = lane.as_ref().map_or(Self::EXTERNAL, LaneName::as_str);
            return Err(InvalidTeamInstanceId(format!("{team}#{lane}")));
        }
        Ok(Self {
            team: team.to_owned(),
            lane: lane.filter(|lane| lane.as_str() != Self::EXTERNAL),
        })
    }

    pub fn team(&self) -> &str {
        &self.team
    }

    pub fn lane(&self) -> Option<&LaneName> {
        self.lane.as_ref()
    }

    pub fn lane_text(&self) -> &str {
        self.lane.as_ref().map_or(Self::EXTERNAL, LaneName::as_str)
    }

    fn decode(value: &str, lenient: bool) -> Result<Self, InvalidTeamInstanceId> {
        let invalid = || InvalidTeamInstanceId(value.to_owned());
        let (team, lane) = value.split_once('#').ok_or_else(invalid)?;
        if lane.is_empty() {
            return Err(invalid());
        }
        let lane = match lane {
            Self::EXTERNAL => None,
            lane if lenient => Some(LaneName::dashed(lane)),
            lane => Some(lane.parse().map_err(|_| invalid())?),
        };
        Self::new(team, lane).map_err(|_| invalid())
    }
}

impl FromStr for TeamInstanceId {
    type Err = InvalidTeamInstanceId;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::decode(value, false)
    }
}

impl TryFrom<String> for TeamInstanceId {
    type Error = InvalidTeamInstanceId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::decode(&value, true)
    }
}

impl From<TeamInstanceId> for String {
    fn from(value: TeamInstanceId) -> Self {
        value.to_string()
    }
}

impl fmt::Display for TeamInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.team, self.lane_text())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LaneName(String);

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InvalidLane(String);

impl LaneName {
    pub const TRUNK: &'static str = "root";

    pub fn trunk() -> Self {
        Self(Self::TRUNK.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn dashed(raw: &str) -> Self {
        let dashed = raw.replace(|ch: char| ch.is_whitespace() || ch == '#', "-");
        Self(if dashed.is_empty() {
            "-".to_owned()
        } else {
            dashed
        })
    }

    pub fn is_flat(raw: &str) -> bool {
        !raw.is_empty()
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }
}

impl FromStr for LaneName {
    type Err = InvalidLane;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.is_empty() || value.contains('#') || value.chars().any(char::is_whitespace) {
            return Err(InvalidLane(format!(
                "invalid lane name `{value}`; expected non-empty text without `#` or whitespace"
            )));
        }
        Ok(Self(value.to_owned()))
    }
}

impl TryFrom<String> for LaneName {
    type Error = InvalidLane;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<LaneName> for String {
    fn from(value: LaneName) -> Self {
        value.0
    }
}

impl fmt::Display for LaneName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LaneHome {
    Trunk,
    Worktree,
    Foreign,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "LaneWire", into = "LaneWire")]
pub struct Lane {
    home: LaneHome,
    path: String,
    name: Option<LaneName>,
}

#[derive(Serialize, Deserialize)]
struct LaneWire {
    home: LaneHome,
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<LaneName>,
}

impl TryFrom<LaneWire> for Lane {
    type Error = InvalidLane;

    fn try_from(wire: LaneWire) -> Result<Self, Self::Error> {
        if !Path::new(&wire.path).is_absolute() {
            return Err(InvalidLane(format!(
                "lane path `{}` is not absolute",
                wire.path
            )));
        }
        Ok(Self {
            home: wire.home,
            path: wire.path,
            name: wire.name,
        })
    }
}

impl From<Lane> for LaneWire {
    fn from(lane: Lane) -> Self {
        Self {
            home: lane.home,
            path: lane.path,
            name: lane.name,
        }
    }
}

impl Lane {
    pub(crate) fn own(home: LaneHome, path: impl Into<String>) -> Self {
        Self {
            home,
            path: path.into(),
            name: None,
        }
    }

    pub(crate) fn named(self, name: LaneName) -> Self {
        Self {
            name: Some(name),
            ..self
        }
    }

    pub(crate) fn home(&self) -> LaneHome {
        self.home
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn name(&self) -> Option<&LaneName> {
        self.name.as_ref()
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(crate) fn own_lane(&self) -> Self {
        Self::own(self.home, self.path.clone())
    }

    pub fn is_trunk(&self) -> bool {
        self.home == LaneHome::Trunk && self.name.is_none()
    }

    pub fn pin_name(&self) -> Option<LaneName> {
        match (&self.name, self.home) {
            (Some(name), _) => Some(name.clone()),
            (None, LaneHome::Worktree) => Some(self.routing_name()),
            (None, LaneHome::Trunk | LaneHome::Foreign) => None,
        }
    }

    pub fn routing_name(&self) -> LaneName {
        match (&self.name, self.home) {
            (Some(name), _) => name.clone(),
            (None, LaneHome::Trunk) => LaneName::trunk(),
            (None, LaneHome::Worktree | LaneHome::Foreign) => {
                LaneName::dashed(self.basename().unwrap_or_default())
            }
        }
    }

    pub fn adopt(self, stamp: Option<&str>) -> Self {
        if self.name.is_some() {
            return self;
        }
        let Some(stamp) = stamp.filter(|stamp| !stamp.is_empty()) else {
            return self;
        };
        let owned = stamp == self.routing_name().as_str();
        match stamp.parse::<LaneName>() {
            Ok(name) if !owned => self.named(name),
            _ => self,
        }
    }

    fn basename(&self) -> Option<&str> {
        Path::new(&self.path)
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
    }
}

pub(crate) fn deserialize_lane_lenient<'de, D>(deserializer: D) -> Result<Option<Lane>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

macro_rules! validated_string_id {
    ($name:ident) => {
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = InvalidId;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::parse(s)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let raw = String::deserialize(deserializer)?;
                Self::parse(&raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

macro_rules! uuid_v7_id {
    ($(#[$meta:meta])* $name:ident, $prefix:literal) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new() -> Self {
                Self(format!("{}_{}", $prefix, Uuid::now_v7().simple()))
            }

            pub fn parse(value: &str) -> Result<Self, InvalidId> {
                validate_uuid_id(
                    value,
                    $prefix,
                    stringify!($name),
                    concat!("`", $prefix, "_` followed by 32 hex characters"),
                )?;
                Ok(Self(value.to_owned()))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn short(&self) -> &str {
                &self.0[self.0.len() - 12..]
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        validated_string_id!($name);
    };
}

fn is_uuid_hex(rest: &str) -> bool {
    rest.len() == 32
        && rest
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'))
}

fn validate_uuid_id(
    value: &str,
    prefix: &str,
    kind: &'static str,
    expected: &'static str,
) -> Result<(), InvalidId> {
    let valid = value
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(is_uuid_hex);
    if !valid {
        return Err(InvalidId::new(kind, value, expected));
    }
    Ok(())
}

uuid_v7_id!(RunId, "run");
uuid_v7_id!(
    #[derive(PartialOrd, Ord)]
    WorkflowRunId,
    "wf"
);
uuid_v7_id!(
    #[derive(PartialOrd, Ord)]
    TaskId,
    "task"
);

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct FireId(String);

impl FireId {
    const PREFIX: &'static str = "fire";

    pub fn new(task: &TaskId) -> Self {
        Self(format!(
            "{}_{}_{}",
            Self::PREFIX,
            task.short_hex(),
            Uuid::now_v7().simple()
        ))
    }

    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        let invalid = || {
            InvalidId::new(
                "FireId",
                value,
                "`fire_` followed by 32 hex characters, `_`, and 32 hex characters",
            )
        };
        let rest = value
            .strip_prefix(Self::PREFIX)
            .and_then(|rest| rest.strip_prefix('_'))
            .ok_or_else(invalid)?;
        let (task, fire) = rest.split_once('_').ok_or_else(invalid)?;
        if !is_uuid_hex(task) || !is_uuid_hex(fire) {
            return Err(invalid());
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn task(&self) -> TaskId {
        TaskId(format!(
            "task_{}",
            &self.0[Self::PREFIX.len() + 1..Self::PREFIX.len() + 33]
        ))
    }
}

impl TaskId {
    fn short_hex(&self) -> &str {
        &self.0["task_".len()..]
    }
}

validated_string_id!(FireId);

uuid_v7_id!(EventId, "evt");
uuid_v7_id!(SidebarInstanceId, "sb");

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct MessageId(String);

const MESSAGE_ID_PREFIX: &str = "msg_";
const MESSAGE_ID_LEN: usize = 16;
const BASE32HEX: &[u8; 32] = b"0123456789abcdefghijklmnopqrstuv";
static LAST_SHORT_ID: std::sync::Mutex<(u64, u32)> = std::sync::Mutex::new((0, 0));

impl MessageId {
    pub fn new() -> Self {
        Self(new_short_id(MESSAGE_ID_PREFIX))
    }

    pub(crate) fn derived(at: jiff::Timestamp, key: &str) -> Self {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(key.as_bytes());
        let suffix = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        let millis = u64::try_from(at.as_millisecond()).unwrap_or(0) & ((1 << 48) - 1);
        let sortable = (u128::from(millis) << 32) | u128::from(suffix);
        Self(encode_short_id(MESSAGE_ID_PREFIX, sortable))
    }

    pub(crate) fn successor(&self) -> Self {
        // Constructors validate the 16 base32hex digits, so this parse cannot fail.
        let value = u128::from_str_radix(&self.0[MESSAGE_ID_PREFIX.len()..], 32)
            .expect("MessageId contains 16 base32hex digits");
        Self(encode_short_id(MESSAGE_ID_PREFIX, value + 1))
    }

    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        parse_short_id(
            MESSAGE_ID_PREFIX,
            value,
            "MessageId",
            "`msg_` followed by 16 lowercase base32hex characters",
        )
        .map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn shown(&self) -> String {
        shown_short_id(MESSAGE_ID_PREFIX, &self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageToken(String);

impl MessageToken {
    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        parse_short_token(
            MESSAGE_ID_PREFIX,
            value,
            "`msg_` followed by 16 lowercase base32hex characters, or their last 8",
        )
        .map(Self)
    }

    pub fn newest<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a MessageId>,
    ) -> Option<&'a MessageId> {
        ids.into_iter()
            .filter(|id| names_short_id(&self.0, &id.0))
            .max()
    }
}

impl fmt::Display for MessageToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for MessageToken {
    type Err = InvalidId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct AskId(String);

const ASK_ID_PREFIX: &str = "ask_";

impl AskId {
    pub fn new() -> Self {
        Self(new_short_id(ASK_ID_PREFIX))
    }

    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        parse_short_id(
            ASK_ID_PREFIX,
            value,
            "AskId",
            "`ask_` followed by 16 lowercase base32hex characters",
        )
        .map(Self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn shown(&self) -> String {
        shown_short_id(ASK_ID_PREFIX, &self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskToken(String);

impl AskToken {
    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        parse_short_token(
            ASK_ID_PREFIX,
            value,
            "`ask_` followed by 16 lowercase base32hex characters, or their last 8",
        )
        .map(Self)
    }

    pub fn newest<'a>(&self, ids: impl IntoIterator<Item = &'a AskId>) -> Option<&'a AskId> {
        ids.into_iter()
            .filter(|id| names_short_id(&self.0, &id.0))
            .max_by(|left, right| left.0.cmp(&right.0))
    }
}

impl fmt::Display for AskToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Default for AskId {
    fn default() -> Self {
        Self::new()
    }
}

validated_string_id!(AskId);

const SHOWN_LEN: usize = 8;

fn shown_short_id(prefix: &str, stored: &str) -> String {
    format!("{prefix}{}", &stored[stored.len() - SHOWN_LEN..])
}

fn is_base32hex(token: &str) -> bool {
    token
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'v'))
}

fn parse_short_id(
    prefix: &str,
    value: &str,
    kind: &'static str,
    expected: &'static str,
) -> Result<String, InvalidId> {
    value
        .strip_prefix(prefix)
        .filter(|token| token.len() == MESSAGE_ID_LEN && is_base32hex(token))
        .map(|_| value.to_owned())
        .ok_or_else(|| InvalidId::new(kind, value, expected))
}

fn parse_short_token(
    prefix: &str,
    value: &str,
    expected: &'static str,
) -> Result<String, InvalidId> {
    value
        .strip_prefix(prefix)
        .filter(|token| matches!(token.len(), MESSAGE_ID_LEN | SHOWN_LEN) && is_base32hex(token))
        .map(|_| value.to_owned())
        .ok_or_else(|| InvalidId::new("id", value, expected))
}

fn names_short_id(token: &str, stored: &str) -> bool {
    stored.ends_with(token.split_once('_').map_or(token, |(_, tail)| tail))
}

fn new_short_id(prefix: &str) -> String {
    let uuid = Uuid::now_v7().as_u128();
    let timestamp_ms = (uuid >> 80) as u64;
    let random_suffix = uuid as u32;
    let (timestamp_ms, suffix) = next_short_id_parts(timestamp_ms, random_suffix);
    let sortable = ((timestamp_ms as u128) << 32) | u128::from(suffix);
    encode_short_id(prefix, sortable)
}

fn encode_short_id(prefix: &str, sortable: u128) -> String {
    let mut token = String::with_capacity(prefix.len() + MESSAGE_ID_LEN);
    token.push_str(prefix);
    for shift in (0..80).step_by(5).rev() {
        let index = ((sortable >> shift) & 0x1f) as usize;
        token.push(BASE32HEX[index] as char);
    }
    token
}

fn next_short_id_parts(timestamp_ms: u64, random_suffix: u32) -> (u64, u32) {
    let mut last = LAST_SHORT_ID
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (mut next_ms, mut next_suffix) = (timestamp_ms, random_suffix);
    if next_ms < last.0 || (next_ms == last.0 && next_suffix <= last.1) {
        next_ms = last.0;
        next_suffix = last.1.wrapping_add(1);
        if next_suffix == 0 {
            next_ms = next_ms.saturating_add(1);
        }
    }
    *last = (next_ms, next_suffix);
    (next_ms, next_suffix)
}

impl Default for MessageId {
    fn default() -> Self {
        Self::new()
    }
}

validated_string_id!(MessageId);

macro_rules! string_label_impls {
    ($name:ident) => {
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<$name> for String {
            fn eq(&self, other: &$name) -> bool {
                *self == other.0
            }
        }

        impl std::ops::Deref for $name {
            type Target = str;

            fn deref(&self) -> &str {
                &self.0
            }
        }

        impl std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
    };
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentKind(String);

impl AgentKind {
    pub fn new_unchecked(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

string_label_impls!(AgentKind);

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LoginName(String);

impl LoginName {
    pub const DEFAULT: &'static str = "default";

    pub fn default_login() -> Self {
        Self(Self::DEFAULT.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_default(&self) -> bool {
        self.0 == Self::DEFAULT
    }
}

impl Default for LoginName {
    fn default() -> Self {
        Self::default_login()
    }
}

impl FromStr for LoginName {
    type Err = InvalidId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let valid = (1..=32).contains(&s.len())
            && s.bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            && s.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
            });
        if !valid {
            return Err(InvalidId::new(
                "account name",
                s,
                "1-32 characters of `a-z`, `0-9`, `_` or `-`, starting with a letter or digit",
            ));
        }
        Ok(Self(s.to_owned()))
    }
}

impl TryFrom<String> for LoginName {
    type Error = InvalidId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<LoginName> for String {
    fn from(value: LoginName) -> Self {
        value.0
    }
}

impl fmt::Display for LoginName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::borrow::Borrow<str> for LoginName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LoginKey {
    pub kind: AgentKind,
    pub name: LoginName,
}

impl LoginKey {
    pub(crate) fn new(kind: AgentKind, name: LoginName) -> Self {
        Self { kind, name }
    }

    pub fn default_for(kind: AgentKind) -> Self {
        Self::new(kind, LoginName::default_login())
    }
}

impl FromStr for LoginKey {
    type Err = InvalidId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidId::new("account key", s, "`<kind>@<name>`");
        let (kind, name) = s.split_once('@').ok_or_else(invalid)?;
        if kind.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            kind: AgentKind::new_unchecked(kind),
            name: name.parse()?,
        })
    }
}

impl TryFrom<String> for LoginKey {
    type Error = InvalidId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<LoginKey> for String {
    fn from(value: LoginKey) -> Self {
        value.to_string()
    }
}

impl fmt::Display for LoginKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.kind, self.name)
    }
}

pub type RoomLogins = std::collections::BTreeMap<AgentKind, LoginName>;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentSessionId(String);

impl AgentSessionId {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_provisional(&self) -> bool {
        self.0.starts_with("launch_")
    }
}

impl From<String> for AgentSessionId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for AgentSessionId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

string_label_impls!(AgentSessionId);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct PaneId(String);

impl PaneId {
    pub fn from_parts(mux: MuxName, raw: impl AsRef<str>) -> Self {
        Self(format!("{}:{}", mux.as_str(), raw.as_ref()))
    }

    pub fn parse(value: &str) -> Result<Self, InvalidId> {
        let invalid = || InvalidId::new("pane id", value, "`<mux>:<raw_pane_id>`");
        let (head, tail) = value.split_once(':').ok_or_else(invalid)?;
        if head != MuxName::Zellij.as_str() && head != MuxName::Tmux.as_str() {
            return Err(invalid());
        }
        if tail.is_empty() {
            return Err(invalid());
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn mux(&self) -> MuxName {
        let (head, _) = self
            .0
            .split_once(':')
            .expect("PaneId invariant: contains ':'");
        head.parse()
            .expect("PaneId invariant: prefix is a valid MuxName")
    }

    pub fn raw(&self) -> &str {
        let (_, tail) = self
            .0
            .split_once(':')
            .expect("PaneId invariant: contains ':'");
        tail
    }

    pub fn creation_ordinal(&self) -> Option<u64> {
        let raw = self.raw();
        let digits_start = raw
            .as_bytes()
            .iter()
            .rposition(|byte| !byte.is_ascii_digit())
            .map_or(0, |last_non_digit| last_non_digit + 1);
        raw.get(digits_start..)
            .filter(|tail| !tail.is_empty())
            .and_then(|tail| tail.parse::<u64>().ok())
    }
}

validated_string_id!(PaneId);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FocusNonce(Uuid);

impl FocusNonce {
    pub(crate) fn new() -> Self {
        Self(Uuid::now_v7())
    }
}

impl std::fmt::Display for FocusNonce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

pub(crate) fn lenient_lane_name<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<LaneName>, D::Error> {
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw
        .filter(|raw| !raw.is_empty())
        .map(|raw| LaneName::dashed(&raw)))
}

pub(crate) fn dashed_name(raw: &str) -> String {
    raw.replace('/', "-")
}

#[cfg(test)]
mod tests;
