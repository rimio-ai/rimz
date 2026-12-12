use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::Value;
use serde_json::value::RawValue;

use super::collector::trace_sample_with_prices_json;
use crate::agents::samples::{
    self, ChannelInput, FileContent, FileRoot, InputStep, SqliteTable, Step,
};

struct OrderedObject(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for OrderedObject {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct OrderedObjectVisitor;

        impl<'de> Visitor<'de> for OrderedObjectVisitor {
            type Value = OrderedObject;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    entries.push((key, value));
                }
                Ok(OrderedObject(entries))
            }
        }

        deserializer.deserialize_map(OrderedObjectVisitor)
    }
}

#[derive(Serialize)]
struct SqliteChannelOut<'a> {
    #[serde(rename = "type")]
    channel_type: &'static str,
    #[serde(skip_serializing_if = "is_default_root")]
    root: FileRoot,
    path: &'a str,
    tables: BTreeMap<String, SqliteTable>,
}

fn is_default_root(root: &FileRoot) -> bool {
    *root == FileRoot::ProviderHome
}

fn quote_sqlite_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn text_cell_to_json(text: &str) -> Value {
    let trimmed = text.trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(parsed @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(text)
    {
        return parsed;
    }
    Value::String(text.to_owned())
}

fn sql_value_to_json(value: ValueRef<'_>, table: &str, col: &str) -> Result<Value, String> {
    match value {
        ValueRef::Null => Ok(Value::Null),
        ValueRef::Integer(number) => Ok(Value::from(number)),
        ValueRef::Real(number) => serde_json::Number::from_f64(number)
            .map(Value::Number)
            .ok_or_else(|| format!("non-finite float in `{table}.{col}`")),
        ValueRef::Text(bytes) => {
            let text = std::str::from_utf8(bytes)
                .map_err(|err| format!("non-UTF-8 text in `{table}.{col}`: {err}"))?;
            Ok(text_cell_to_json(text))
        }
        ValueRef::Blob(bytes) => Err(format!(
            "unsupported BLOB value ({} bytes) in `{table}.{col}`",
            bytes.len()
        )),
    }
}

fn decode_sqlite_tables(bytes: &[u8]) -> Result<BTreeMap<String, SqliteTable>, String> {
    let temp = tempfile::tempdir().map_err(|err| format!("creating temp dir: {err}"))?;
    let db_path = temp.path().join("source.db");
    fs::write(&db_path, bytes).map_err(|err| format!("writing decoded sqlite db: {err}"))?;
    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|err| format!("opening decoded sqlite db: {err}"))?;

    let mut table_stmt = conn
        .prepare(
            "SELECT name, sql FROM sqlite_master \
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND sql IS NOT NULL \
             ORDER BY name",
        )
        .map_err(|err| format!("preparing sqlite_master query: {err}"))?;
    let table_defs = table_stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|err| format!("querying sqlite_master: {err}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| format!("reading sqlite_master rows: {err}"))?;

    let mut tables = BTreeMap::new();
    for (table_name, ddl) in table_defs {
        let quoted_table = quote_sqlite_ident(&table_name);
        let pragma_sql = format!("PRAGMA table_info({quoted_table})");
        let mut pragma_stmt = conn
            .prepare(&pragma_sql)
            .map_err(|err| format!("preparing table_info for `{table_name}`: {err}"))?;
        let col_info = pragma_stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(5)?,
                ))
            })
            .map_err(|err| format!("querying table_info for `{table_name}`: {err}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| format!("reading table_info for `{table_name}`: {err}"))?;

        let col_names: Vec<String> = col_info.iter().map(|(name, _, _)| name.clone()).collect();
        let has_explicit_rowid_col = col_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case("rowid"));
        let pk_cols: Vec<_> = col_info.iter().filter(|(_, _, pk)| *pk > 0).collect();
        let has_integer_pk = pk_cols.len() == 1 && pk_cols[0].1.eq_ignore_ascii_case("INTEGER");

        let quoted_cols = col_names
            .iter()
            .map(|name| quote_sqlite_ident(name))
            .collect::<Vec<_>>()
            .join(", ");

        let with_rowid_sql =
            format!("SELECT rowid, {quoted_cols} FROM {quoted_table} ORDER BY rowid");
        let (has_rowid, mut row_stmt) = match conn.prepare(&with_rowid_sql) {
            Ok(stmt) => (true, stmt),
            Err(_) => {
                let plain_sql = format!("SELECT {quoted_cols} FROM {quoted_table}");
                let stmt = conn
                    .prepare(&plain_sql)
                    .map_err(|err| format!("preparing row scan for `{table_name}`: {err}"))?;
                (false, stmt)
            }
        };

        let mut raw_rows: Vec<(Option<i64>, BTreeMap<String, Value>)> = Vec::new();
        let mut rows_iter = row_stmt
            .query([])
            .map_err(|err| format!("querying rows of `{table_name}`: {err}"))?;
        while let Some(row) = rows_iter
            .next()
            .map_err(|err| format!("stepping rows of `{table_name}`: {err}"))?
        {
            let rowid = if has_rowid {
                Some(
                    row.get::<_, i64>(0)
                        .map_err(|err| format!("reading rowid of `{table_name}`: {err}"))?,
                )
            } else {
                None
            };
            let offset = usize::from(has_rowid);
            let mut map = BTreeMap::new();
            for (idx, col_name) in col_names.iter().enumerate() {
                let raw_val = row
                    .get_ref(idx + offset)
                    .map_err(|err| format!("reading `{table_name}.{col_name}`: {err}"))?;
                let json_val = sql_value_to_json(raw_val, &table_name, col_name)?;
                map.insert(col_name.clone(), json_val);
            }
            raw_rows.push((rowid, map));
        }

        let needs_explicit_rowid = has_rowid
            && !has_explicit_rowid_col
            && !has_integer_pk
            && raw_rows
                .iter()
                .enumerate()
                .any(|(idx, (rowid, _))| *rowid != Some(i64::try_from(idx + 1).unwrap_or(0)));

        let rows = raw_rows
            .into_iter()
            .map(|(rowid, mut map)| {
                if needs_explicit_rowid && let Some(id) = rowid {
                    map.insert("rowid".to_owned(), Value::from(id));
                }
                map
            })
            .collect();

        tables.insert(table_name, SqliteTable { ddl, rows });
    }

    Ok(tables)
}

fn indent_multiline(text: &str, spaces: usize) -> String {
    let pad = " ".repeat(spaces);
    let mut out = String::with_capacity(text.len() + text.matches('\n').count() * spaces);
    for (idx, line) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
            out.push_str(&pad);
        }
        out.push_str(line);
    }
    out
}

fn rewrite_step_channel(
    raw_step: &RawValue,
    replacement: &SqliteChannelOut<'_>,
) -> Result<String, String> {
    let step_obj: OrderedObject = serde_json::from_str(raw_step.get())
        .map_err(|err| format!("parsing step object: {err}"))?;
    let pretty_channel = serde_json::to_string_pretty(replacement)
        .map_err(|err| format!("serializing sqlite channel: {err}"))?;
    let indented_channel = indent_multiline(&pretty_channel, 6);

    let mut replaced = false;
    let mut parts = Vec::with_capacity(step_obj.0.len());
    for (key, value) in step_obj.0 {
        let encoded_key =
            serde_json::to_string(&key).map_err(|err| format!("encoding step key: {err}"))?;
        if key == "channel" {
            replaced = true;
            parts.push(format!("      {encoded_key}: {indented_channel}"));
        } else {
            parts.push(format!("      {encoded_key}: {}", value.get()));
        }
    }
    if !replaced {
        return Err("step object did not contain a `channel` field".to_owned());
    }
    Ok(format!("    {{\n{}\n    }}", parts.join(",\n")))
}

fn rewrite_sample_json(
    raw: &str,
    replacements: &BTreeMap<usize, SqliteChannelOut<'_>>,
) -> Result<String, String> {
    let top: OrderedObject =
        serde_json::from_str(raw).map_err(|err| format!("parsing sample object: {err}"))?;
    let mut top_parts = Vec::with_capacity(top.0.len());
    let mut saw_steps = false;

    for (key, value) in top.0 {
        let encoded_key =
            serde_json::to_string(&key).map_err(|err| format!("encoding top-level key: {err}"))?;
        if key == "steps" {
            saw_steps = true;
            let raw_steps: Vec<Box<RawValue>> = serde_json::from_str(value.get())
                .map_err(|err| format!("parsing sample steps array: {err}"))?;
            let mut rendered_steps = Vec::with_capacity(raw_steps.len());
            for (idx, raw_step) in raw_steps.iter().enumerate() {
                if let Some(replacement) = replacements.get(&idx) {
                    rendered_steps.push(rewrite_step_channel(raw_step, replacement)?);
                } else {
                    rendered_steps.push(format!("    {}", raw_step.get()));
                }
            }
            top_parts.push(format!(
                "  {encoded_key}: [\n{}\n  ]",
                rendered_steps.join(",\n")
            ));
        } else {
            top_parts.push(format!("  {encoded_key}: {}", value.get()));
        }
    }

    if !saw_steps {
        return Err("sample JSON did not contain a `steps` array".to_owned());
    }
    Ok(format!("{{\n{}\n}}\n", top_parts.join(",\n")))
}

fn relative_sample_label(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

#[test]
#[expect(
    clippy::print_stdout,
    reason = "conversion tool reports per-sample trace-equality results to stdout"
)]
fn convert_base64_samples_to_sqlite() {
    let corpus_root = samples::corpus_dir();
    let loaded = match samples::corpus() {
        Ok(entries) => entries,
        Err(err) => panic!("failed to load corpus: {err}"),
    };

    if std::env::var_os("CONVERT_BASE64_SQLITE").is_none() {
        let remaining: Vec<String> = loaded
            .iter()
            .filter(|entry| {
                entry.sample.steps.iter().any(|step| {
                    matches!(
                        step,
                        Step::Input(InputStep {
                            channel: ChannelInput::File {
                                content: FileContent::Binary(_),
                                ..
                            },
                            ..
                        })
                    )
                })
            })
            .map(|entry| relative_sample_label(&corpus_root, &entry.path))
            .collect();
        assert!(
            remaining.is_empty(),
            "expected all base64 sample steps to be converted to sqlite, still found: {remaining:?}"
        );
        return;
    }

    let prices_json = match fs::read_to_string(samples::replay_prices_path()) {
        Ok(text) => text,
        Err(err) => panic!("failed to read replay prices.json: {err}"),
    };

    let mut converted_files = 0usize;
    let mut converted_steps = 0usize;

    for entry in &loaded {
        let mut replacements: BTreeMap<usize, SqliteChannelOut<'_>> = BTreeMap::new();
        for (idx, step) in entry.sample.steps.iter().enumerate() {
            if let Step::Input(InputStep {
                channel:
                    ChannelInput::File {
                        root,
                        path,
                        content: FileContent::Binary(bytes),
                    },
                ..
            }) = step
            {
                let tables = match decode_sqlite_tables(bytes) {
                    Ok(tables) => tables,
                    Err(err) => panic!(
                        "{} step {idx}: failed to decode sqlite payload: {err}",
                        entry.path.display()
                    ),
                };
                replacements.insert(
                    idx,
                    SqliteChannelOut {
                        channel_type: "sqlite",
                        root: *root,
                        path: path.as_str(),
                        tables,
                    },
                );
            }
        }
        if replacements.is_empty() {
            continue;
        }

        let label = relative_sample_label(&corpus_root, &entry.path);
        let trace_before = match trace_sample_with_prices_json(&entry.sample, Some(&prices_json)) {
            Ok(trace) => trace,
            Err(err) => panic!("{label}: trace_before failed: {err}"),
        };
        let raw_before = match fs::read_to_string(&entry.path) {
            Ok(text) => text,
            Err(err) => panic!("{label}: reading raw sample: {err}"),
        };
        let rewritten = match rewrite_sample_json(&raw_before, &replacements) {
            Ok(text) => text,
            Err(err) => panic!("{label}: rewriting sample JSON: {err}"),
        };
        let converted_sample = match samples::parse_sample(&rewritten) {
            Ok(sample) => sample,
            Err(err) => panic!("{label}: converted sample failed validation: {err}"),
        };
        let trace_after = match trace_sample_with_prices_json(&converted_sample, Some(&prices_json))
        {
            Ok(trace) => trace,
            Err(err) => panic!("{label}: trace_after failed: {err}"),
        };

        assert_eq!(
            trace_before, trace_after,
            "{label}: replay trace diverged after base64 -> sqlite conversion"
        );

        if let Err(err) = fs::write(&entry.path, rewritten) {
            panic!("{label}: writing converted sample: {err}");
        }

        let count = replacements.len();
        converted_files += 1;
        converted_steps += count;
        println!("{label}: {count} step(s) converted, trace_before == trace_after");
    }

    assert_eq!(
        converted_files, 31,
        "expected to convert 31 files with base64 steps"
    );
    assert_eq!(converted_steps, 37, "expected to convert 37 base64 steps");
    println!(
        "total: {converted_steps} steps across {converted_files} files converted, all traces equal"
    );
}
