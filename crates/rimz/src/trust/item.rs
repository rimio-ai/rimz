use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};

use super::diff::ItemDiff;
use super::privilege::ItemPrivilege;

pub(super) const HASH_PREFIX: &str = "sha256:";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Agent,
    Subagent,
    Team,
    Trait,
    Workflow,
    Task,
    Lsp,
    Env,
    Account,
}

impl ItemKind {
    pub const ALL: [Self; 9] = [
        Self::Agent,
        Self::Subagent,
        Self::Team,
        Self::Trait,
        Self::Workflow,
        Self::Task,
        Self::Lsp,
        Self::Env,
        Self::Account,
    ];

    pub const CONFIG_KINDS: [Self; 4] = [Self::Task, Self::Lsp, Self::Env, Self::Account];

    pub const DEFINITION_KINDS: [Self; 4] = [Self::Agent, Self::Subagent, Self::Team, Self::Trait];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Subagent => "subagent",
            Self::Team => "team",
            Self::Trait => "trait",
            Self::Workflow => "workflow",
            Self::Task => "task",
            Self::Lsp => "lsp",
            Self::Env => "env",
            Self::Account => "account",
        }
    }

    pub fn valid_kinds_display() -> String {
        Self::ALL
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    const fn contains_kind(slice: &[Self], target: Self) -> bool {
        let mut i = 0;
        while i < slice.len() {
            if slice[i] as u8 == target as u8 {
                return true;
            }
            i += 1;
        }
        false
    }

    pub const fn is_config_item(self) -> bool {
        Self::contains_kind(&Self::CONFIG_KINDS, self)
    }

    pub const fn is_definition_item(self) -> bool {
        Self::contains_kind(&Self::DEFINITION_KINDS, self)
    }

    pub(super) const fn definition_namespace(self) -> Option<&'static str> {
        match self {
            Self::Agent => Some("agents"),
            Self::Subagent => Some("subagents"),
            Self::Team => Some("teams"),
            Self::Trait => Some("traits"),
            Self::Workflow | Self::Task | Self::Lsp | Self::Env | Self::Account => None,
        }
    }

    pub(super) const fn from_definition_item_type(
        item_type: crate::packs::ItemType,
    ) -> Option<Self> {
        match item_type {
            crate::packs::ItemType::Agents => Some(Self::Agent),
            crate::packs::ItemType::Subagents => Some(Self::Subagent),
            crate::packs::ItemType::Teams => Some(Self::Team),
            crate::packs::ItemType::Traits => Some(Self::Trait),
            crate::packs::ItemType::Skills | crate::packs::ItemType::Workflows => None,
        }
    }

    fn parse_kind(raw: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.as_str() == raw)
    }
}

impl fmt::Display for ItemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ItemSelectorErr {
    #[error(
        "invalid item selector `{raw}`: expected `<kind>:<name>` with kind one of: {}",
        ItemKind::valid_kinds_display()
    )]
    Format { raw: String },
    #[error(
        "unknown item kind `{kind}` in `{raw}`: valid kinds are {}",
        ItemKind::valid_kinds_display()
    )]
    UnknownKind { kind: String, raw: String },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemId {
    pub kind: ItemKind,
    pub name: String,
}

impl ItemId {
    pub fn new(kind: ItemKind, name: impl Into<String>) -> Self {
        Self {
            kind,
            name: name.into(),
        }
    }

    pub fn selector(&self) -> String {
        format!("{}:{}", self.kind.as_str(), self.name)
    }

    pub fn display_escaped(&self) -> String {
        format!(
            "{}:{}",
            self.kind.as_str(),
            crate::packs::one_line(&self.name)
        )
    }
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.kind.as_str(), self.name)
    }
}

impl FromStr for ItemId {
    type Err = ItemSelectorErr;

    fn from_str(raw: &str) -> std::result::Result<Self, Self::Err> {
        let Some((kind_str, name)) = raw.split_once(':') else {
            return Err(ItemSelectorErr::Format {
                raw: crate::packs::one_line(raw),
            });
        };
        if kind_str.is_empty() || name.is_empty() {
            return Err(ItemSelectorErr::Format {
                raw: crate::packs::one_line(raw),
            });
        }
        let Some(kind) = ItemKind::parse_kind(kind_str) else {
            return Err(ItemSelectorErr::UnknownKind {
                kind: crate::packs::one_line(kind_str),
                raw: crate::packs::one_line(raw),
            });
        };
        Ok(Self {
            kind,
            name: name.to_owned(),
        })
    }
}

impl Serialize for ItemId {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.selector())
    }
}

impl<'de> Deserialize<'de> for ItemId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    New,
    Changed,
    Granted,
    Removed,
    Unreadable,
}

impl ItemState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Changed => "changed",
            Self::Granted => "granted",
            Self::Removed => "removed",
            Self::Unreadable => "unreadable",
        }
    }
}

impl fmt::Display for ItemState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HeldItemRefusalInner {
    requested: Option<ItemId>,
    held: ItemId,
    state: ItemState,
    reason: Option<String>,
    project_root: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldItemRefusal(Box<HeldItemRefusalInner>);

impl HeldItemRefusal {
    pub fn direct(
        held: ItemId,
        state: ItemState,
        reason: Option<String>,
        project_root: Option<PathBuf>,
    ) -> Self {
        Self(Box::new(HeldItemRefusalInner {
            requested: None,
            held,
            state,
            reason,
            project_root,
        }))
    }

    pub fn reached(
        requested: ItemId,
        held: ItemId,
        state: ItemState,
        reason: Option<String>,
        project_root: Option<PathBuf>,
    ) -> Self {
        Self(Box::new(HeldItemRefusalInner {
            requested: (requested != held).then_some(requested),
            held,
            state,
            reason,
            project_root,
        }))
    }

    pub fn for_requester(&self, requested: ItemId) -> Self {
        Self(Box::new(HeldItemRefusalInner {
            requested: (requested != self.0.held).then_some(requested),
            held: self.0.held.clone(),
            state: self.0.state,
            reason: self.0.reason.clone(),
            project_root: self.0.project_root.clone(),
        }))
    }

    pub fn requested(&self) -> Option<&ItemId> {
        self.0.requested.as_ref()
    }

    pub fn held(&self) -> &ItemId {
        &self.0.held
    }

    pub fn state(&self) -> ItemState {
        self.0.state
    }

    pub fn reason(&self) -> Option<&str> {
        self.0.reason.as_deref()
    }

    pub fn project_root(&self) -> Option<&Path> {
        self.0.project_root.as_deref()
    }

    pub fn grant_command(&self) -> String {
        format!("rimz trust grant {}", self.0.held.display_escaped())
    }

    pub fn remedy(&self) -> String {
        let cmd = self.grant_command();
        if self.0.state == ItemState::Unreadable {
            format!("fix readability, then run `{cmd}`")
        } else {
            format!("run `{cmd}`")
        }
    }
}

impl fmt::Display for HeldItemRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let held = self.0.held.display_escaped();
        let remedy = self.remedy();
        let state = self.0.state;
        match &self.0.requested {
            Some(req) if req != &self.0.held => {
                let req = req.display_escaped();
                match (&self.0.reason, state) {
                    (Some(reason), ItemState::Unreadable) => write!(
                        f,
                        "{req} reaches unreadable repository item {held}: {}; {remedy}",
                        crate::packs::one_line(reason),
                    ),
                    (None, ItemState::Unreadable) => {
                        write!(
                            f,
                            "{req} reaches unreadable repository item {held}; {remedy}"
                        )
                    }
                    (Some(reason), _) => write!(
                        f,
                        "{req} reaches held repository item {held} ({state}: {}); {remedy}",
                        crate::packs::one_line(reason),
                    ),
                    (None, _) => write!(
                        f,
                        "{req} reaches held repository item {held} ({state}); {remedy}",
                    ),
                }
            }
            _ => match (&self.0.reason, state) {
                (Some(reason), ItemState::Unreadable) => write!(
                    f,
                    "repository item {held} is unreadable: {}; {remedy}",
                    crate::packs::one_line(reason),
                ),
                (None, ItemState::Unreadable) => {
                    write!(f, "repository item {held} is unreadable; {remedy}")
                }
                (Some(reason), _) => write!(
                    f,
                    "repository item {held} is held ({state}: {}); {remedy}",
                    crate::packs::one_line(reason),
                ),
                (None, _) => write!(f, "repository item {held} is held ({state}); {remedy}"),
            },
        }
    }
}

impl std::error::Error for HeldItemRefusal {}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ItemReport {
    pub id: ItemId,
    pub state: ItemState,
    pub current_digest: Option<String>,
    pub granted_digest: Option<String>,
    pub granted_at: Option<Timestamp>,
    pub diff: Option<ItemDiff>,
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privilege: Option<ItemPrivilege>,
    #[serde(skip)]
    pub source_path: Option<PathBuf>,
}

pub(super) fn sha256_prefixed(bytes: &[u8]) -> String {
    format!("{HASH_PREFIX}{}", hex::encode(Sha256::digest(bytes)))
}

pub(super) fn toml_to_canonical_json(value: &toml::Value) -> (String, Value) {
    let json_value = toml_value_to_json(value);
    // Canonical serde_json::Value trees contain only JSON-valid scalars, arrays, and maps.
    let json = serde_json::to_string(&json_value).expect("canonical JSON value serializes");
    (json, json_value)
}

const TOML_TAG_KEY: &str = "$rimz_toml";
const TOML_TAG_TYPE_KEY: &str = "type";
const TOML_TAG_VALUE_KEY: &str = "value";

fn tagged_toml_value(kind: &str, value: String) -> Value {
    let mut map = Map::with_capacity(3);
    map.insert(TOML_TAG_KEY.to_owned(), Value::Null);
    map.insert(TOML_TAG_TYPE_KEY.to_owned(), Value::String(kind.to_owned()));
    map.insert(TOML_TAG_VALUE_KEY.to_owned(), Value::String(value));
    Value::Object(map)
}

pub(super) fn tagged_toml_leaf(value: &Value) -> Option<(&str, &str)> {
    let map = value.as_object()?;
    if map.len() != 3 || !matches!(map.get(TOML_TAG_KEY), Some(Value::Null)) {
        return None;
    }
    let kind = map.get(TOML_TAG_TYPE_KEY)?.as_str()?;
    let raw = map.get(TOML_TAG_VALUE_KEY)?.as_str()?;
    matches!(kind, "float" | "datetime").then_some((kind, raw))
}

fn toml_value_to_json(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(text) => Value::String(text.clone()),
        toml::Value::Integer(num) => Value::Number((*num).into()),
        toml::Value::Float(num) => Number::from_f64(*num)
            .map(Value::Number)
            .unwrap_or_else(|| tagged_toml_value("float", num.to_string())),
        toml::Value::Boolean(flag) => Value::Bool(*flag),
        toml::Value::Datetime(dt) => tagged_toml_value("datetime", dt.to_string()),
        toml::Value::Array(items) => Value::Array(items.iter().map(toml_value_to_json).collect()),
        toml::Value::Table(table) => {
            let sorted: BTreeMap<&String, &toml::Value> = table.iter().collect();
            let mut map = Map::with_capacity(sorted.len());
            for (key, child) in sorted {
                map.insert(key.clone(), toml_value_to_json(child));
            }
            Value::Object(map)
        }
    }
}

pub(super) fn item_record_filename(id: &ItemId) -> String {
    let mut slug = String::new();
    let mut prev_underscore = false;
    for ch in id.name.chars() {
        if slug.len() >= 40 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if ch == '-' || ch == '_' {
            if !(ch == '_' && prev_underscore) {
                slug.push(ch);
                prev_underscore = ch == '_';
            }
        } else if !prev_underscore && !slug.is_empty() {
            slug.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = slug.trim_matches('_');
    let safe_slug = if trimmed.is_empty() { "item" } else { trimmed };
    let digest = Sha256::digest(id.selector().as_bytes());
    let short_hash = hex::encode(&digest[..8]);
    format!("{}-{safe_slug}-{short_hash}.toml", id.kind.as_str())
}
