use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, de};

use crate::utils::time::{format_duration_compact, parse_compact_duration};

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct MiddlewareConfig {
    pub launch: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub data: BTreeMap<String, MiddlewareDataSource>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct MiddlewareDataSource {
    pub command: Vec<String>,
    #[serde(serialize_with = "crate::utils::time::duration_serde::serialize")]
    pub every: Duration,
    #[serde(serialize_with = "crate::utils::time::duration_serde::serialize")]
    pub timeout: Duration,
}

const DATA_NAME_MAX_BYTES: usize = 64;
const DEFAULT_EVERY: Duration = Duration::from_secs(5 * 60);
const EVERY_RANGE: RangeInclusive<Duration> =
    Duration::from_secs(10)..=Duration::from_secs(24 * 3_600);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const TIMEOUT_RANGE: RangeInclusive<Duration> = Duration::from_secs(1)..=Duration::from_secs(60);

impl MiddlewareConfig {
    pub(crate) fn is_valid_stem(stem: &str) -> bool {
        validate_stem(stem).is_ok()
    }

    pub(crate) fn validate_data_name(name: &str) -> Result<(), String> {
        let mut chars = name.chars();
        let well_formed = chars.next().is_some_and(|first| first.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
            && name.len() <= DATA_NAME_MAX_BYTES;
        if well_formed {
            return Ok(());
        }
        Err(format!(
            "must start with a lowercase letter and use only lowercase letters, digits, `_`, and `-`, \
             at most {DATA_NAME_MAX_BYTES} bytes"
        ))
    }
}

fn validate_stem(stem: &str) -> Result<(), String> {
    if stem.trim().is_empty() {
        return Err("middleware.launch entries cannot be empty".to_owned());
    }
    if stem.contains('/') || stem.contains('\\') {
        return Err(format!(
            "middleware.launch entry `{stem}` cannot contain a path separator"
        ));
    }
    if stem.contains('\0') {
        return Err("middleware.launch entries cannot contain a NUL byte".to_owned());
    }
    if stem == "." || stem == ".." {
        return Err(format!(
            "middleware.launch entry `{stem}` cannot be `.` or `..`"
        ));
    }
    Ok(())
}

impl<'de> Deserialize<'de> for MiddlewareConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let toml::Value::Table(mut fields) = toml::Value::deserialize(deserializer)? else {
            return Err(de::Error::custom("middleware must be a [middleware] table"));
        };
        let launch = fields
            .remove("launch")
            .map(parse_launch_list::<D::Error>)
            .transpose()?
            .unwrap_or_default();
        let data = fields
            .remove("data")
            .map(parse_data_sources)
            .transpose()
            .map_err(de::Error::custom)?
            .unwrap_or_default();
        if let Some(key) = fields.keys().next() {
            return Err(de::Error::custom(format!(
                "unknown key `middleware.{key}`; only `middleware.launch` and `middleware.data` are valid"
            )));
        }
        Ok(Self { launch, data })
    }
}

fn parse_launch_list<E: de::Error>(value: toml::Value) -> Result<Vec<String>, E> {
    let toml::Value::Array(items) = value else {
        return Err(de::Error::custom(
            "middleware.launch must be a list of file stems",
        ));
    };
    items
        .into_iter()
        .map(|item| {
            let toml::Value::String(stem) = item else {
                return Err(de::Error::custom(
                    "middleware.launch entries must be strings",
                ));
            };
            validate_stem(&stem).map_err(de::Error::custom)?;
            Ok(stem)
        })
        .collect()
}

fn parse_data_sources(
    value: toml::Value,
) -> Result<BTreeMap<String, MiddlewareDataSource>, String> {
    let toml::Value::Table(rows) = value else {
        return Err(
            "`middleware.data` must be a table of `[middleware.data.<name>]` sources".to_owned(),
        );
    };
    rows.into_iter()
        .map(|(name, row)| {
            MiddlewareConfig::validate_data_name(&name)
                .map_err(|rule| format!("data source name `middleware.data.{name}` {rule}"))?;
            let source = parse_data_source(&format!("middleware.data.{name}"), row)?;
            Ok((name, source))
        })
        .collect()
}

fn parse_data_source(key: &str, value: toml::Value) -> Result<MiddlewareDataSource, String> {
    let toml::Value::Table(mut fields) = value else {
        return Err(format!(
            "`{key}` must be a table with `command`, `every`, and `timeout`"
        ));
    };
    let command = parse_data_command(key, fields.remove("command"))?;
    let every = parse_data_duration(
        key,
        "every",
        fields.remove("every"),
        DEFAULT_EVERY,
        EVERY_RANGE,
    )?;
    let timeout = parse_data_duration(
        key,
        "timeout",
        fields.remove("timeout"),
        DEFAULT_TIMEOUT,
        TIMEOUT_RANGE,
    )?;
    if let Some(field) = fields.keys().next() {
        return Err(format!(
            "unknown key `{key}.{field}`; only `command`, `every`, and `timeout` are valid"
        ));
    }
    Ok(MiddlewareDataSource {
        command,
        every,
        timeout,
    })
}

fn parse_data_command(key: &str, value: Option<toml::Value>) -> Result<Vec<String>, String> {
    let shape = format!(
        "`{key}.command` must be an argv array such as [\"prog\", \"--json\"] whose first entry names \
         a program (run a pipeline as [\"sh\", \"-c\", \"...\"])"
    );
    let Some(toml::Value::Array(items)) = value else {
        return Err(shape);
    };
    let command = items
        .into_iter()
        .map(|item| match item {
            toml::Value::String(arg) => Ok(arg),
            _ => Err(shape.clone()),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if command.first().is_none_or(String::is_empty) {
        return Err(shape);
    }
    Ok(command)
}

fn parse_data_duration(
    key: &str,
    field: &str,
    value: Option<toml::Value>,
    default: Duration,
    range: RangeInclusive<Duration>,
) -> Result<Duration, String> {
    let Some(value) = value else {
        return Ok(default);
    };
    let parsed = match &value {
        toml::Value::String(raw) => parse_compact_duration(raw).ok(),
        _ => None,
    };
    match parsed {
        Some(duration) if range.contains(&duration) => Ok(duration),
        _ => Err(format!(
            "`{key}.{field}` must be a duration from {} to {} such as \"{}\", got {value}",
            format_duration_compact(*range.start()),
            format_duration_compact(*range.end()),
            format_duration_compact(default),
        )),
    }
}
