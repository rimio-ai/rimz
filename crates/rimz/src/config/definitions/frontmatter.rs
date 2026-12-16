use std::collections::BTreeMap;
use std::path::Path;

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, SeqAccess, Visitor},
};

use crate::agents::PermissionMode;
use crate::config::{IdleCompact, IdleCompactParseError};

use super::DefinitionErr;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(super) struct AgentFrontmatter {
    #[serde(rename = "name")]
    _name: Option<String>,
    pub harness: Option<String>,
    pub extends: Option<String>,
    pub isolation: Option<crate::config::Isolation>,
    pub empty_dir: Option<bool>,
    pub description: Option<String>,
    pub model: Option<String>,
    #[serde(skip)]
    pub inherit_model: bool,
    pub tier: Option<String>,
    pub mode: Option<PermissionMode>,
    pub effort: Option<String>,
    pub fast: Option<crate::agents::Toggle>,
    pub code_mode: Option<crate::agents::Toggle>,
    #[serde(default, deserialize_with = "token_count")]
    pub auto_compact: Option<String>,
    #[serde(default, deserialize_with = "number_text")]
    pub budget: Option<String>,
    #[serde(default, deserialize_with = "number_text")]
    pub timeout: Option<String>,
    pub keep_warm: Option<crate::config::KeepWarmPolicy>,
    pub headroom: Option<String>,
    #[serde(default, deserialize_with = "idle_compact")]
    pub idle_compact: Option<IdleCompact>,
    #[serde(default, deserialize_with = "smart_compact")]
    pub smart_compact: Option<crate::config::FlipCompact>,
    pub model_reminder: Option<bool>,
    #[serde(default, deserialize_with = "list")]
    pub traits: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub tools: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub capabilities: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub subagents: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub skills: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub mcps: Option<Vec<String>>,
    #[serde(rename = "env", default, deserialize_with = "ignore_env")]
    _env: (),
    #[serde(skip)]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(rename = "agent", default, deserialize_with = "retired_profile_agent")]
    _agent: (),
}

pub(super) const AGENT_STRING_FIELDS: [&str; 6] = [
    "harness",
    "description",
    "model",
    "tier",
    "effort",
    "headroom",
];

pub(super) const AGENT_LIST_FIELDS: [&str; 7] = [
    "traits",
    "tools",
    "capabilities",
    "allowed-tools",
    "subagents",
    "skills",
    "mcps",
];

pub(super) fn is_plus(entry: &str) -> bool {
    entry.trim_start().starts_with('+')
}

pub(super) fn added(entry: &str) -> &str {
    let entry = entry.trim();
    entry.strip_prefix('+').unwrap_or(entry).trim()
}

fn merge_list(list: &mut Option<Vec<String>>, below: Option<&Vec<String>>, key: fn(&str) -> &str) {
    let Some(below) = below else { return };
    let Some(written) = list
        .as_ref()
        .filter(|list| list.iter().any(|entry| is_plus(entry)))
    else {
        if list.is_none() {
            *list = Some(below.clone());
        }
        return;
    };
    let mut entries: Vec<&str> = Vec::new();
    for entry in written.iter().map(|entry| added(entry)) {
        if !entries.contains(&entry) {
            entries.push(entry);
        }
    }
    let pending = below.iter().any(|entry| is_plus(entry));
    let spell = |entry: &&str| {
        if pending {
            format!("+{entry}")
        } else {
            (*entry).to_owned()
        }
    };
    let mut merged = Vec::new();
    let mut replaced: Vec<&str> = Vec::new();
    for held in below {
        let held_key = key(added(held));
        if !entries.iter().any(|entry| key(entry) == held_key) {
            merged.push(held.clone());
        } else if !replaced.contains(&held_key) {
            replaced.push(held_key);
            merged.extend(
                entries
                    .iter()
                    .filter(|entry| key(entry) == held_key)
                    .map(spell),
            );
        }
    }
    merged.extend(
        entries
            .iter()
            .filter(|entry| !replaced.contains(&key(entry)))
            .map(spell),
    );
    *list = Some(merged);
}

pub(super) fn tool_key(entry: &str) -> &str {
    crate::agents::canonical_tool_name(entry.split('(').next().unwrap_or("").trim())
}

pub(super) fn marked_name(entry: &str) -> &str {
    entry
        .rsplit_once(':')
        .map_or(entry, |(name, _)| name)
        .trim()
}

fn merge_env(
    env: &mut Option<BTreeMap<String, String>>,
    parent: Option<&BTreeMap<String, String>>,
) {
    let Some(parent) = parent else { return };
    let merged = env.get_or_insert_with(BTreeMap::new);
    for (key, value) in parent {
        merged.entry(key.clone()).or_insert_with(|| value.clone());
    }
}

macro_rules! fill {
    ($to:ident, $from:ident; $($field:ident),* $(,)?) => { $(
        if $to.$field.is_none() {
            $to.$field = $from.$field.clone();
        }
    )* };
}

impl AgentFrontmatter {
    pub(super) fn inherit(&mut self, parent: &Self) {
        if self.model.is_none() && self.tier.is_none() && !self.inherit_model {
            self.model.clone_from(&parent.model);
            self.tier.clone_from(&parent.tier);
            self.inherit_model = parent.inherit_model;
        }
        fill!(self, parent;
            isolation,
            empty_dir,
            mode,
            effort,
            fast,
            code_mode,
            auto_compact,
            budget,
            timeout,
            model_reminder,
            keep_warm,
            headroom,
            idle_compact,
            smart_compact
        );
        self.merge_lists(parent);
        merge_env(&mut self.env, parent.env.as_ref());
    }

    pub(super) fn inherit_base(&mut self, base: &Self, namespace: &str, delegates: bool) {
        let mut base = base.clone().for_namespace(namespace);
        if delegates {
            base.subagents = None;
        }
        if self.model.is_none() && self.tier.is_none() && !self.inherit_model {
            self.model.clone_from(&base.model);
        }
        fill!(self, base;
            isolation,
            empty_dir,
            mode,
            budget,
            timeout,
            model_reminder,
            keep_warm,
            headroom,
            idle_compact,
            smart_compact
        );
        self.merge_lists(&base);
    }

    fn merge_lists(&mut self, below: &Self) {
        if self.tools.is_none() && self.capabilities.is_none() {
            self.tools.clone_from(&below.tools);
            self.capabilities.clone_from(&below.capabilities);
        } else if self.tools.is_some() {
            merge_list(&mut self.tools, below.tools.as_ref(), tool_key);
        } else {
            merge_list(
                &mut self.capabilities,
                below.capabilities.as_ref(),
                marked_name,
            );
        }
        merge_list(
            &mut self.allowed_tools,
            below.allowed_tools.as_ref(),
            str::trim,
        );
        merge_list(&mut self.skills, below.skills.as_ref(), str::trim);
        merge_list(&mut self.mcps, below.mcps.as_ref(), marked_name);
        merge_list(&mut self.subagents, below.subagents.as_ref(), str::trim);
    }

    fn lists(&self) -> [(&'static str, Option<&Vec<String>>); 6] {
        [
            ("tools", self.tools.as_ref()),
            ("capabilities", self.capabilities.as_ref()),
            ("allowed-tools", self.allowed_tools.as_ref()),
            ("skills", self.skills.as_ref()),
            ("mcps", self.mcps.as_ref()),
            ("subagents", self.subagents.as_ref()),
        ]
    }

    pub(super) fn check_plus(&self) -> Result<(), String> {
        if self.tools.is_some() && self.capabilities.is_some() {
            return Err(
                "sets both `capabilities:` and `tools:`; keep one: `capabilities:` names what \
                 the agent may do, `tools:` the provider's own tool names"
                    .to_owned(),
            );
        }
        for (key, list) in self.lists() {
            let Some(list) = list else { continue };
            if list.iter().any(|entry| entry.trim() == "+") {
                return Err(format!(
                    "sets `{key}:` with a bare `+`; write `+` and the entry it adds"
                ));
            }
            if list.iter().any(|entry| is_plus(entry)) && !list.iter().all(|entry| is_plus(entry)) {
                return Err(format!(
                    "sets `{key}:` mixing `+` entries with plain ones; write every entry with `+` \
                     to add to the inherited list, or none to replace it"
                ));
            }
            if !list.iter().any(|entry| is_plus(entry)) {
                continue;
            }
            if let Some(entry) = list.iter().find(|entry| added(entry).starts_with('+')) {
                return Err(format!(
                    "sets `{key}:` with `{}`, which starts with `+` after its own; write one `+` \
                     and the entry it adds",
                    entry.trim()
                ));
            }
            if !matches!(key, "capabilities" | "mcps") {
                continue;
            }
            for (at, entry) in list.iter().enumerate() {
                let entry = added(entry);
                if list[..at]
                    .iter()
                    .map(|earlier| added(earlier))
                    .any(|earlier| earlier != entry && marked_name(earlier) == marked_name(entry))
                {
                    return Err(format!(
                        "lists `{}` in `{key}:` with two different marks; keep one",
                        marked_name(entry)
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn settle_plus(&mut self, kind: &str) -> Result<AddedNames, String> {
        for (key, list) in self.lists() {
            if list.is_some_and(|list| list.iter().any(|entry| is_plus(entry)))
                && matches!(key, "tools" | "capabilities" | "allowed-tools")
            {
                return Err(format!(
                    "sets `{key}:` with `+` entries, but neither its chain nor the {kind} harness \
                     base lists `{key}`; write the full list"
                ));
            }
        }
        let mut added_names = AddedNames::default();
        for (list, names) in [
            (&mut self.skills, &mut added_names.skills),
            (&mut self.mcps, &mut added_names.mcps),
        ] {
            if list
                .as_ref()
                .is_some_and(|list| list.iter().any(|entry| is_plus(entry)))
            {
                *names = list
                    .take()
                    .map(|list| list.iter().map(|entry| added(entry).to_owned()).collect());
            }
        }
        Ok(added_names)
    }

    pub(super) fn for_namespace(mut self, namespace: &str) -> Self {
        if namespace == "subagents" {
            self.idle_compact = None;
            self.keep_warm = None;
            self.subagents = None;
        } else {
            self.timeout = None;
        }
        self
    }
}

#[derive(Default)]
pub(super) struct AddedNames {
    pub skills: Option<Vec<String>>,
    pub mcps: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TeamFrontmatter {
    #[serde(rename = "keep-warm")]
    pub keep_warm: Option<crate::config::KeepWarmPolicy>,
    pub name: Option<String>,
    #[serde(rename = "description")]
    _description: Option<String>,
    pub layout: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::config::agents::deserialize_optional_nonempty"
    )]
    pub leader: Option<String>,
    #[serde(default, deserialize_with = "list")]
    pub stages: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub traits: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub consensus: Option<Vec<String>>,
    #[serde(default, deserialize_with = "blank_as_empty")]
    pub roles: Vec<RoleFrontmatter>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(super) struct RoleFrontmatter {
    pub profile: String,
    pub role: Option<String>,
    #[serde(default, deserialize_with = "list")]
    pub owns: Option<Vec<String>>,
    pub model: Option<String>,
    pub tier: Option<String>,
    pub mode: Option<PermissionMode>,
    pub effort: Option<String>,
    pub fast: Option<crate::agents::Toggle>,
    #[serde(default, deserialize_with = "token_count")]
    pub auto_compact: Option<String>,
    #[serde(default, deserialize_with = "flip_compact")]
    pub flip_compact: Option<String>,
    #[serde(default, deserialize_with = "idle_compact")]
    pub idle_compact: Option<IdleCompact>,
    #[serde(default, deserialize_with = "smart_compact")]
    pub smart_compact: Option<crate::config::FlipCompact>,
    #[serde(default, deserialize_with = "number_text")]
    pub budget: Option<String>,
    pub keep_warm: Option<crate::config::KeepWarmPolicy>,
    pub model_reminder: Option<bool>,
    #[serde(default, deserialize_with = "list")]
    pub traits: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub tools: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub capabilities: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub subagents: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub skills: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub mcps: Option<Vec<String>>,
    #[serde(default, deserialize_with = "list")]
    pub signals: Option<Vec<SignalFrontmatter>>,
    #[serde(rename = "meka", default, deserialize_with = "retired_role_meka")]
    _meka: (),
    #[serde(rename = "agent", default, deserialize_with = "retired_role_agent")]
    _agent: (),
}

impl RoleFrontmatter {
    pub(super) fn overlay(&self) -> AgentFrontmatter {
        AgentFrontmatter {
            model: self.model.clone(),
            tier: self.tier.clone(),
            mode: self.mode,
            effort: self.effort.clone(),
            fast: self.fast,
            auto_compact: self.auto_compact.clone(),
            idle_compact: self.idle_compact,
            smart_compact: self.smart_compact,
            budget: self.budget.clone(),
            model_reminder: self.model_reminder,
            tools: self.tools.clone(),
            capabilities: self.capabilities.clone(),
            allowed_tools: self.allowed_tools.clone(),
            subagents: self.subagents.clone(),
            skills: self.skills.clone(),
            mcps: self.mcps.clone(),
            ..AgentFrontmatter::default()
        }
    }
}

fn retired_profile_agent_key(value: &str) -> &'static str {
    if crate::agents::find_runtime(value.trim()).is_some() {
        "harness"
    } else {
        "extends"
    }
}

fn retired_optional_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned))
}

fn yaml_scalar_value(value: &str) -> String {
    if !value.contains(['\n', '\r'])
        && serde_saphyr::from_str::<BTreeMap<String, serde_json::Value>>(&format!("k: {value}"))
            .ok()
            .and_then(|mut map| map.remove("k"))
            .and_then(|parsed| parsed.as_str().map(str::to_owned))
            .as_deref()
            == Some(value)
    {
        return value.to_owned();
    }
    if value.contains(['\n', '\r']) {
        serde_json::to_string(value).unwrap_or_else(|_| format!("'{}'", value.replace('\'', "''")))
    } else {
        format!("'{}'", value.replace('\'', "''"))
    }
}

fn retired_profile_agent<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    let message = match retired_optional_string(deserializer)? {
        Some(value) => {
            let key = retired_profile_agent_key(&value);
            let formatted = yaml_scalar_value(&value);
            format!("`agent:` was replaced; write `{key}: {formatted}`")
        }
        None => {
            "`agent:` was replaced by `harness:` (provider runtime) and `extends:` (parent profile)"
                .to_owned()
        }
    };
    Err(serde::de::Error::custom(message))
}

fn retired_role_agent<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    let message = match retired_optional_string(deserializer)? {
        Some(value) => {
            let formatted = yaml_scalar_value(&value);
            format!("role key `agent:` was replaced; write `profile: {formatted}`")
        }
        None => "role key `agent:` was replaced by `profile:`".to_owned(),
    };
    Err(serde::de::Error::custom(message))
}

fn retired_role_meka<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    IgnoredAny::deserialize(deserializer)?;
    Err(serde::de::Error::custom(
        "role still sets `meka:`; its model decides the runtime",
    ))
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum SignalFrontmatter {
    Selector(String),
    Binding(SignalBindingFrontmatter),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SignalBindingFrontmatter {
    pub signal: String,
    #[serde(rename = "match")]
    pub matches: Option<BTreeMap<String, String>>,
    pub prompt: Option<String>,
}

fn list<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Vec<T>>, D::Error> {
    blank_as_empty(deserializer).map(Some)
}

fn blank_as_empty<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

fn off_or_count<'de, D: Deserializer<'de>>(deserializer: D) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Scalar {
        Boolean(bool),
        Text(String),
        Integer(u64),
    }
    match Scalar::deserialize(deserializer).ok()? {
        Scalar::Boolean(false) => Some("off".to_owned()),
        Scalar::Boolean(true) => None,
        Scalar::Text(text) => Some(text),
        Scalar::Integer(count) => Some(count.to_string()),
    }
}

fn idle_compact<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<IdleCompact>, D::Error> {
    let invalid = || serde::de::Error::custom(IdleCompactParseError);
    let raw = off_or_count(deserializer).ok_or_else(invalid)?;
    raw.parse().map(Some).map_err(|_| invalid())
}

fn flip_compact<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    off_or_count(deserializer).map(Some).ok_or_else(|| {
        serde::de::Error::custom(
            "flip-compact takes a token count such as '120k', a percentage such as '70%', or 'off'",
        )
    })
}

fn smart_compact<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<crate::config::FlipCompact>, D::Error> {
    let invalid = || {
        serde::de::Error::custom(
            "smart-compact takes a token count such as '200k', a percentage such as '70%', or 'off'",
        )
    };
    let Some(raw) = flip_compact(deserializer).map_err(|_| invalid())? else {
        return Ok(None);
    };
    if raw.trim().eq_ignore_ascii_case("off") {
        return Ok(Some(crate::config::FlipCompact::Off));
    }
    crate::store::message::AutoCompact::parse(&raw)
        .map(|line| Some(crate::config::FlipCompact::Threshold(line)))
        .map_err(|_| invalid())
}

fn token_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Count {
        Text(String),
        Integer(u64),
    }
    Ok(Some(match Count::deserialize(deserializer)? {
        Count::Text(text) => text,
        Count::Integer(count) => count.to_string(),
    }))
}

fn number_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Text(String),
        Integer(i64),
        Float(f64),
    }
    Ok(Some(match Number::deserialize(deserializer)? {
        Number::Text(text) => text,
        Number::Integer(number) => number.to_string(),
        Number::Float(number) => number.to_string(),
    }))
}

pub(crate) fn split<'a>(path: &Path, text: &'a str) -> Result<(&'a str, &'a str), DefinitionErr> {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or("");
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return Err(DefinitionErr::new(path, "is missing YAML frontmatter"));
    }
    let mut offset = first.len();
    for line in lines {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Ok((&text[first.len()..offset], &text[offset + line.len()..]));
        }
        offset += line.len();
    }
    Err(DefinitionErr::new(
        path,
        "never closes its frontmatter with `---`",
    ))
}

fn ignore_env<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    IgnoredAny::deserialize(deserializer)?;
    Ok(())
}

fn parse_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::PassThrough,
        lowercase_radix_prefixes_only: true,
    }
}

pub(super) fn from_yaml<T: serde::de::DeserializeOwned>(
    yaml: &str,
) -> Result<T, serde_saphyr::Error> {
    serde_saphyr::from_str_with_options(yaml, parse_options())
}

fn is_valid_env_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with('-')
        && !key.contains(['=', '\0'])
        && !key.chars().any(char::is_whitespace)
}

fn is_plain_decimal_int(raw: &str) -> bool {
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    digits == "0"
        || (digits
            .as_bytes()
            .first()
            .is_some_and(|b| matches!(b, b'1'..=b'9'))
            && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn is_leading_zero_int(raw: &str) -> bool {
    let digits = raw
        .strip_prefix('+')
        .or_else(|| raw.strip_prefix('-'))
        .unwrap_or(raw);
    digits.len() > 1 && digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit())
}

fn span_slice(yaml: &str, location: serde_saphyr::Location) -> Option<&str> {
    let span = location.span();
    let start = usize::try_from(span.byte_offset()?).ok()?;
    let len = usize::try_from(span.byte_len()?).ok()?;
    yaml.get(start..start.checked_add(len)?)
}

enum EnvScalar {
    String(String),
    Int,
    Float,
    Bool,
    Null,
    Seq,
    Map,
}

impl<'de> Deserialize<'de> for EnvScalar {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EnvScalarVisitor;

        impl<'de> Visitor<'de> for EnvScalarVisitor {
            type Value = EnvScalar;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a string or plain decimal integer")
            }

            fn visit_bool<E>(self, _value: bool) -> Result<Self::Value, E> {
                Ok(EnvScalar::Bool)
            }

            fn visit_i64<E>(self, _value: i64) -> Result<Self::Value, E> {
                Ok(EnvScalar::Int)
            }

            fn visit_u64<E>(self, _value: u64) -> Result<Self::Value, E> {
                Ok(EnvScalar::Int)
            }

            fn visit_i128<E>(self, _value: i128) -> Result<Self::Value, E> {
                Ok(EnvScalar::Int)
            }

            fn visit_u128<E>(self, _value: u128) -> Result<Self::Value, E> {
                Ok(EnvScalar::Int)
            }

            fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E> {
                Ok(EnvScalar::Float)
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(EnvScalar::String(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(EnvScalar::String(value))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(EnvScalar::Null)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(EnvScalar::Null)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(EnvScalar::Seq)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(EnvScalar::Map)
            }
        }

        deserializer.deserialize_any(EnvScalarVisitor)
    }
}

enum RawEnv {
    Map(Vec<(String, serde_saphyr::Spanned<EnvScalar>)>),
    List,
    Other,
}

impl<'de> Deserialize<'de> for RawEnv {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RawEnvVisitor;

        impl<'de> Visitor<'de> for RawEnvVisitor {
            type Value = RawEnv;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a YAML mapping of KEY: value pairs")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some((key, value)) =
                    map.next_entry::<String, serde_saphyr::Spanned<EnvScalar>>()?
                {
                    entries.push((key, value));
                }
                Ok(RawEnv::Map(entries))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(RawEnv::List)
            }

            fn visit_bool<E>(self, _value: bool) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_i64<E>(self, _value: i64) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_u64<E>(self, _value: u64) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_i128<E>(self, _value: i128) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_u128<E>(self, _value: u128) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_f64<E>(self, _value: f64) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_str<E>(self, _value: &str) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_bytes<E>(self, _value: &[u8]) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawEnv::Other)
            }

            fn visit_some<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                IgnoredAny::deserialize(deserializer)?;
                Ok(RawEnv::Other)
            }
        }

        deserializer.deserialize_any(RawEnvVisitor)
    }
}

#[derive(Deserialize)]
struct EnvDoc {
    env: RawEnv,
}

fn parse_env(
    path: &Path,
    yaml: &str,
    with_location: bool,
) -> Result<BTreeMap<String, String>, DefinitionErr> {
    let doc: EnvDoc = from_yaml(yaml).map_err(|error| {
        DefinitionErr::new(
            path,
            yaml_error("malformed frontmatter", &error, with_location),
        )
    })?;
    validate_raw_env(path, yaml, doc.env)
}

pub(super) fn parse_env_value(
    path: &Path,
    value: &str,
) -> Result<BTreeMap<String, String>, String> {
    let raw: RawEnv =
        from_yaml(value).map_err(|error| format!("is not one YAML value: {error}"))?;
    validate_raw_env(path, value, raw).map_err(|error| error.to_string())
}

fn validate_raw_env(
    path: &Path,
    yaml: &str,
    raw: RawEnv,
) -> Result<BTreeMap<String, String>, DefinitionErr> {
    let entries = match raw {
        RawEnv::Map(entries) => entries,
        RawEnv::List => {
            return Err(DefinitionErr::new(
                path,
                "sets `env:` as a list, not a map; write `env:` as a YAML mapping of `KEY: value` \
                 pairs",
            ));
        }
        RawEnv::Other => {
            return Err(DefinitionErr::new(
                path,
                "sets `env:` to a non-map value; write `env:` as a YAML mapping of `KEY: value` \
                 pairs",
            ));
        }
    };
    let refuse = |key: &str, kind: &str| {
        DefinitionErr::new(
            path,
            format!(
                "sets `env.{key}` to {kind}; env values must be strings or plain decimal \
                 integers, so quote the value"
            ),
        )
    };
    let mut env = BTreeMap::new();
    for (key, spanned) in entries {
        if !is_valid_env_key(&key) {
            return Err(DefinitionErr::new(
                path,
                format!(
                    "sets invalid `env` key {key:?}; env keys must be non-empty, must not start \
                     with `-`, and must not contain `=`, whitespace, or NUL"
                ),
            ));
        }
        let value = match spanned.value {
            EnvScalar::String(text) => text,
            EnvScalar::Int => match span_slice(yaml, spanned.defined) {
                Some(raw) if is_plain_decimal_int(raw) => raw.to_owned(),
                _ => return Err(refuse(&key, "a non-plain integer")),
            },
            EnvScalar::Float => match span_slice(yaml, spanned.defined) {
                Some(raw)
                    if is_plain_decimal_int(raw)
                        && raw.parse::<i128>().is_err()
                        && raw.parse::<u128>().is_err() =>
                {
                    raw.to_owned()
                }
                Some(raw) if is_leading_zero_int(raw) => {
                    return Err(refuse(&key, "a non-plain integer"));
                }
                _ => return Err(refuse(&key, "a float")),
            },
            EnvScalar::Bool => return Err(refuse(&key, "a boolean")),
            EnvScalar::Null => return Err(refuse(&key, "null")),
            EnvScalar::Seq => return Err(refuse(&key, "a list")),
            EnvScalar::Map => return Err(refuse(&key, "a map")),
        };
        env.insert(key, value);
    }
    Ok(env)
}

pub(super) trait Frontmatter: serde::de::DeserializeOwned {
    fn finish(
        &mut self,
        _path: &Path,
        _yaml: &str,
        _keys: &BTreeMap<String, IgnoredAny>,
        _with_location: bool,
    ) -> Result<(), DefinitionErr> {
        Ok(())
    }
}

impl Frontmatter for AgentFrontmatter {
    fn finish(
        &mut self,
        path: &Path,
        yaml: &str,
        keys: &BTreeMap<String, IgnoredAny>,
        with_location: bool,
    ) -> Result<(), DefinitionErr> {
        if keys.contains_key("env") {
            self.env = Some(parse_env(path, yaml, with_location)?);
        }
        Ok(())
    }
}

impl Frontmatter for TeamFrontmatter {}

pub(super) fn has_key(yaml: &str, key: &str) -> bool {
    from_yaml::<BTreeMap<String, IgnoredAny>>(yaml).is_ok_and(|keys| keys.contains_key(key))
}

struct BareMessage;

impl serde_saphyr::Localizer for BareMessage {
    fn attach_location<'a>(
        &self,
        base: std::borrow::Cow<'a, str>,
        _loc: serde_saphyr::Location,
    ) -> std::borrow::Cow<'a, str> {
        base
    }

    fn alias_defined_at(&self, _defined: serde_saphyr::Location) -> String {
        String::new()
    }

    fn alias_used_at(&self, _used: serde_saphyr::Location) -> String {
        String::new()
    }
}

fn yaml_error(prefix: &str, error: &serde_saphyr::Error, with_location: bool) -> String {
    let formatter = serde_saphyr::DefaultMessageFormatter.with_localizer(&BareMessage);
    let detail = error.render_with_options(serde_saphyr::render_options! {
        formatter: &formatter,
        snippets: serde_saphyr::SnippetMode::Off,
    });
    match with_location
        .then(|| error.location().filter(|loc| loc.line() > 0))
        .flatten()
    {
        Some(loc) => format!(
            "{prefix} at line {}, column {}: {detail}",
            loc.line().saturating_add(1),
            loc.column(),
        ),
        None => format!("{prefix}: {detail}"),
    }
}

pub(super) fn parse<T: Frontmatter>(path: &Path, yaml: &str) -> Result<T, DefinitionErr> {
    parse_inner(path, yaml, true)
}

pub(super) fn parse_generated<T: Frontmatter>(path: &Path, yaml: &str) -> Result<T, DefinitionErr> {
    parse_inner(path, yaml, false)
}

fn parse_inner<T: Frontmatter>(
    path: &Path,
    yaml: &str,
    with_location: bool,
) -> Result<T, DefinitionErr> {
    let keys: BTreeMap<String, IgnoredAny> = from_yaml(yaml).map_err(|error| {
        DefinitionErr::new(
            path,
            yaml_error(
                "frontmatter is not a mapping or is malformed",
                &error,
                with_location,
            ),
        )
    })?;
    for (key, message) in [
        (
            "soul",
            "still selects `soul:`; put its prompt body in the definition",
        ),
        (
            "meka",
            "still sets `meka:`; name the runtime base in `harness:`",
        ),
        (
            "signals",
            "sets `signals:`, which rimz reads on a team role; declare the binding on the role that receives the event",
        ),
        (
            "flip-compact",
            "sets `flip-compact:`, which rimz reads on a team role; a solo seat flips no stage",
        ),
    ] {
        if keys.contains_key(key) {
            return Err(DefinitionErr::new(path, message));
        }
    }
    let mut parsed: T = from_yaml(yaml).map_err(|mut error| {
        strip_hidden_expected_fields(&mut error);
        DefinitionErr::new(
            path,
            yaml_error("malformed frontmatter", &error, with_location),
        )
    })?;
    parsed.finish(path, yaml, &keys, with_location)?;
    Ok(parsed)
}

fn strip_hidden_expected_fields(mut error: &mut serde_saphyr::Error) {
    while let serde_saphyr::Error::AliasError { error: inner, .. }
    | serde_saphyr::Error::WithSnippet { error: inner, .. } = error
    {
        error = inner;
    }
    if let serde_saphyr::Error::SerdeUnknownField { expected, .. } = error {
        expected.retain(|field| !["agent", "meka"].contains(field));
    }
}

#[derive(Deserialize)]
struct FrontmatterName {
    name: Option<String>,
}

fn probe_name_in_text(text: &str) -> Option<String> {
    let (yaml, _) = split(Path::new(""), text).ok()?;
    from_yaml::<FrontmatterName>(yaml).ok()?.name
}

pub(crate) fn probe_name_in_bytes(bytes: &[u8]) -> Option<String> {
    match std::str::from_utf8(bytes) {
        Ok(text) => probe_name_in_text(text),
        Err(err) => {
            if let Ok(valid_prefix) = std::str::from_utf8(&bytes[..err.valid_up_to()])
                && let Some(end) = valid_prefix.rfind('\n')
                && let Ok((yaml, _)) = split(Path::new(""), &valid_prefix[..=end])
            {
                return from_yaml::<FrontmatterName>(yaml).ok()?.name;
            }
            let lossy = String::from_utf8_lossy(bytes);
            probe_name_in_text(&lossy).filter(|name| !name.contains(char::REPLACEMENT_CHARACTER))
        }
    }
}

pub(super) fn probe_name(
    path: &Path,
    read_text: impl FnOnce(&Path) -> super::TextRead,
    stem: String,
) -> String {
    read_text(path)
        .ok()
        .and_then(|text| probe_name_in_text(&text))
        .unwrap_or(stem)
}

pub(super) fn description(path: &Path, text: Option<&str>) -> Result<String, DefinitionErr> {
    let text = text.unwrap_or("").trim();
    if text.is_empty() {
        return Err(DefinitionErr::new(path, "has no non-empty `description:`"));
    }
    if text.contains(['\n', '\r']) {
        return Err(DefinitionErr::new(
            path,
            "has a multi-line `description:`; keep it to one line",
        ));
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests;
