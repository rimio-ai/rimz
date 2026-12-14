use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::recipe::{PathRoot, Recipe, ScenarioRecipe, SqliteBuilderSpec, TranscriptChannelKind};
use super::recorder::{path_root_tag, read_jsonl_text};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct RawMeta {
    pub(crate) scenario: String,
    pub(crate) adapter: String,
    pub(crate) version: String,
    pub(crate) captured_date: String,
    pub(crate) scratch_home: String,
    pub(crate) scratch_provider_home: String,
    pub(crate) scratch_workspace: String,
    #[serde(default)]
    pub(crate) scratch_other_workspaces: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) preserve_seq: Option<u64>,
    #[serde(default)]
    pub(crate) preserve_probes: Option<usize>,
    #[serde(default)]
    pub(crate) files_snapshotted_at_truncate: bool,
    #[serde(default)]
    pub(crate) prompts: Vec<String>,
    #[serde(default)]
    pub(crate) session_ids: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct RawEvent {
    pub(crate) seq: u64,
    pub(crate) ts_ms: i64,
    pub(crate) channel: String,
    #[serde(default)]
    pub(crate) event: Option<String>,
    pub(crate) payload: Value,
    #[serde(default)]
    pub(crate) transcript_lines: BTreeMap<String, usize>,
    #[serde(default)]
    pub(crate) snapshots_saved: Vec<String>,
    #[serde(default)]
    pub(crate) sqlite_snapshots: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct RawProbe {
    pub(crate) transport: String,
    #[serde(default)]
    pub(crate) url: Option<String>,
    #[serde(default)]
    pub(crate) status: Option<u16>,
    #[serde(default)]
    pub(crate) body: Option<String>,
    #[serde(default)]
    pub(crate) program: Option<String>,
    #[serde(default)]
    pub(crate) args: Vec<String>,
    #[serde(default)]
    pub(crate) exit_code: Option<i32>,
    #[serde(default)]
    pub(crate) stdout: Option<String>,
    #[serde(default)]
    pub(crate) stderr: Option<String>,
}

struct Sanitizer<'a> {
    recipe: &'a Recipe,
    scenario: &'a ScenarioRecipe,
    meta: &'a RawMeta,
    extra_secrets: Vec<String>,
    real_home: Option<String>,
    workspace_slug_pairs: Vec<(String, String)>,
    uuid_map: BTreeMap<String, String>,
    prefixed_map: BTreeMap<String, String>,
    workspace_literal_fields: BTreeSet<&'a str>,
    chunk_list_fields: BTreeSet<&'a str>,
}

fn push_workspace_slug_pairs(pairs: &mut Vec<(String, String)>, raw_ws: &str, sample_ws: &str) {
    if raw_ws.is_empty() {
        return;
    }
    let raw_full = raw_ws.replace(['/', '.'], "-");
    let sample_full = sample_ws.replace(['/', '.'], "-");
    if !raw_full.is_empty() {
        pairs.push((raw_full.clone(), sample_full.clone()));
    }
    let raw_trimmed = raw_full.trim_start_matches('-');
    let sample_trimmed = sample_full.trim_start_matches('-');
    if !raw_trimmed.is_empty() && raw_trimmed != raw_full {
        pairs.push((raw_trimmed.to_owned(), sample_trimmed.to_owned()));
    }
}

impl<'a> Sanitizer<'a> {
    fn new(
        recipe: &'a Recipe,
        scenario: &'a ScenarioRecipe,
        meta: &'a RawMeta,
        extra_secrets: &[String],
    ) -> Self {
        let mut combined_secrets = Vec::new();
        for secret in extra_secrets {
            if !secret.is_empty() && !combined_secrets.iter().any(|existing| existing == secret) {
                combined_secrets.push(secret.clone());
            }
        }
        let real_home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
        let sample_ws = scenario
            .db_workspace
            .as_deref()
            .unwrap_or(&recipe.builder.workspace);
        let mut workspace_slug_pairs = Vec::new();
        if recipe.builder.workspace_slug_replace {
            push_workspace_slug_pairs(
                &mut workspace_slug_pairs,
                &meta.scratch_workspace,
                sample_ws,
            );
            for (name, path) in &meta.scratch_other_workspaces {
                let target = scenario
                    .other_workspace
                    .clone()
                    .unwrap_or_else(|| format!("/workspace/{name}"));
                push_workspace_slug_pairs(&mut workspace_slug_pairs, path, &target);
            }
            workspace_slug_pairs.sort_by_key(|pair| std::cmp::Reverse(pair.0.len()));
        }
        let workspace_literal_fields = recipe
            .builder
            .workspace_literal_fields
            .iter()
            .map(String::as_str)
            .collect();
        let chunk_list_fields = recipe
            .builder
            .chunk_list_fields
            .iter()
            .map(String::as_str)
            .collect();
        Self {
            recipe,
            scenario,
            meta,
            extra_secrets: combined_secrets,
            real_home,
            workspace_slug_pairs,
            uuid_map: BTreeMap::new(),
            prefixed_map: BTreeMap::new(),
            workspace_literal_fields,
            chunk_list_fields,
        }
    }

    fn map_uuid(&mut self, raw: &str) -> String {
        let key = raw.to_ascii_lowercase();
        if let Some(existing) = self.uuid_map.get(&key) {
            return existing.clone();
        }
        let next = self.uuid_map.len() + 1;
        let synthetic = format!("00000000-0000-4000-8000-{next:012}");
        self.uuid_map.insert(key, synthetic.clone());
        synthetic
    }

    fn map_prefixed(&mut self, prefix: &str, raw: &str) -> String {
        if let Some(existing) = self.prefixed_map.get(raw) {
            return existing.clone();
        }
        let next = self.prefixed_map.len() + 1;
        let synthetic = format!("{prefix}_sample_{next:04}");
        self.prefixed_map.insert(raw.to_owned(), synthetic.clone());
        synthetic
    }

    fn scrub_secrets_and_paths(&self, input: &str, workspace_literal: bool) -> String {
        let mut s = input.to_owned();

        for secret in &self.extra_secrets {
            if !secret.is_empty() && s.contains(secret.as_str()) {
                s = s.replace(secret.as_str(), "<REDACTED_SECRET>");
            }
        }

        let sample_ws = self
            .scenario
            .db_workspace
            .as_deref()
            .unwrap_or(&self.recipe.builder.workspace);
        let ws_target = if workspace_literal {
            sample_ws
        } else {
            "{{workspace}}"
        };

        let mut path_pairs: Vec<(&str, String)> = Vec::new();
        if !self.meta.scratch_provider_home.is_empty() {
            path_pairs.push((
                self.meta.scratch_provider_home.as_str(),
                "{{provider_home}}".to_owned(),
            ));
        }
        if !self.meta.scratch_home.is_empty() {
            path_pairs.push((self.meta.scratch_home.as_str(), "{{home}}".to_owned()));
        }
        if !self.meta.scratch_workspace.is_empty() {
            path_pairs.push((self.meta.scratch_workspace.as_str(), ws_target.to_owned()));
        }
        for (name, path) in &self.meta.scratch_other_workspaces {
            if !path.is_empty() {
                let target = self
                    .scenario
                    .other_workspace
                    .clone()
                    .unwrap_or_else(|| format!("/workspace/{name}"));
                path_pairs.push((path.as_str(), target));
            }
        }
        if let Some(real_home) = &self.real_home
            && real_home != &self.meta.scratch_home
        {
            path_pairs.push((real_home.as_str(), "{{home}}".to_owned()));
        }
        path_pairs.sort_by_key(|pair| std::cmp::Reverse(pair.0.len()));
        for (from, to) in path_pairs {
            if s.contains(from) {
                s = s.replace(from, &to);
            }
        }

        for (from_slug, to_slug) in &self.workspace_slug_pairs {
            if s.contains(from_slug.as_str()) {
                s = s.replace(from_slug.as_str(), to_slug);
            }
        }

        s
    }

    fn sanitize_key(&mut self, input: &str) -> String {
        let s = self.scrub_secrets_and_paths(input, false);
        let s = self.rewrite_uuids(&s);
        scrub_markers(&s)
    }

    fn sanitize_str(&mut self, input: &str, workspace_literal: bool) -> String {
        let mut s = input.to_owned();

        if !self.recipe.builder.keep_prompts {
            let tag_upper = self.scenario.slug.to_ascii_uppercase();
            for (idx, prompt) in self.meta.prompts.iter().enumerate() {
                if !prompt.is_empty() && s.contains(prompt.as_str()) {
                    let replacement = format!("<PROMPT_{tag_upper}_{}>", idx + 1);
                    s = s.replace(prompt.as_str(), &replacement);
                }
            }
        }

        s = self.scrub_secrets_and_paths(&s, workspace_literal);
        s = self.rewrite_uuids(&s);
        s = self.rewrite_prefixed_ids(&s);
        s = scrub_markers(&s);
        s
    }

    fn rewrite_uuids(&mut self, input: &str) -> String {
        let bytes = input.as_bytes();
        if bytes.len() < 36 {
            return input.to_owned();
        }
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while i < bytes.len() {
            if i + 36 <= bytes.len()
                && is_uuid_slice(&bytes[i..i + 36])
                && !input[i..i + 36].starts_with("00000000-0000-4000-8000-")
                && (i == 0 || !bytes[i - 1].is_ascii_hexdigit())
                && (i + 36 == bytes.len() || !bytes[i + 36].is_ascii_hexdigit())
            {
                let raw = &input[i..i + 36];
                let mapped = self.map_uuid(raw);
                out.push_str(&mapped);
                i += 36;
                continue;
            }
            if let Some(ch) = input[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        out
    }

    fn rewrite_prefixed_ids(&mut self, input: &str) -> String {
        if self.recipe.builder.id_prefixes.is_empty() {
            return input.to_owned();
        }
        let prefixes: Vec<String> = self.recipe.builder.id_prefixes.clone();
        let bytes = input.as_bytes();
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while i < bytes.len() {
            let mut matched = None;
            let boundary_before =
                i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');
            if boundary_before {
                for prefix in &prefixes {
                    let needle = format!("{prefix}_");
                    if input[i..].starts_with(&needle) {
                        let start_body = i + needle.len();
                        let mut end = start_body;
                        while end < bytes.len()
                            && (bytes[end].is_ascii_alphanumeric()
                                || bytes[end] == b'_'
                                || bytes[end] == b'-')
                        {
                            end += 1;
                        }
                        let body = &input[start_body..end];
                        if body.len() >= 8 && !body.starts_with("sample_") {
                            matched = Some((prefix.as_str(), &input[i..end], end));
                            break;
                        }
                    }
                }
            }
            if let Some((prefix, token, end)) = matched {
                let mapped = self.map_prefixed(prefix, token);
                out.push_str(&mapped);
                i = end;
                continue;
            }
            if let Some(ch) = input[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        out
    }

    fn sanitize_value(&mut self, value: &Value, field_name: Option<&str>) -> Value {
        let workspace_literal =
            field_name.is_some_and(|name| self.workspace_literal_fields.contains(name));
        let is_chunk_list = field_name.is_some_and(|name| self.chunk_list_fields.contains(name));
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
            Value::String(text) => Value::String(self.sanitize_str(text, workspace_literal)),
            Value::Array(items) => {
                if items.len() > 1 && items.iter().all(Value::is_string) {
                    if is_chunk_list {
                        return self.sanitize_chunk_list(items, workspace_literal);
                    }
                    return self.sanitize_string_array(items, workspace_literal);
                }
                Value::Array(
                    items
                        .iter()
                        .map(|item| self.sanitize_value(item, field_name))
                        .collect(),
                )
            }
            Value::Object(map) => {
                let mut out = Map::new();
                for (k, v) in map {
                    let clean_key = self.sanitize_key(k);
                    let clean_val = self.sanitize_value(v, Some(k.as_str()));
                    out.insert(clean_key, clean_val);
                }
                Value::Object(out)
            }
        }
    }

    fn sanitize_chunk_list(&mut self, items: &[Value], workspace_literal: bool) -> Value {
        let raw_strs: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
        let joined_raw = raw_strs.concat();
        let sanitized = self.sanitize_str(&joined_raw, workspace_literal);
        let redistributed = redistribute_sanitized_chunks(&raw_strs, &sanitized);
        Value::Array(redistributed.into_iter().map(Value::String).collect())
    }

    fn sanitize_string_array(&mut self, items: &[Value], workspace_literal: bool) -> Value {
        let raw_strs: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
        let mut offsets = Vec::with_capacity(raw_strs.len() + 1);
        offsets.push(0);
        let mut joined_raw = String::new();
        for s in &raw_strs {
            joined_raw.push_str(s);
            offsets.push(joined_raw.len());
        }
        let mut spans = self.find_split_literal_element_ranges(&joined_raw, &offsets);
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (first, last) in spans {
            if let Some(prev) = merged.last_mut()
                && first <= prev.1
            {
                prev.1 = prev.1.max(last);
            } else {
                merged.push((first, last));
            }
        }
        let mut out = Vec::with_capacity(raw_strs.len());
        let mut span_idx = 0;
        let mut idx = 0;
        while idx < raw_strs.len() {
            if let Some(&(first, last)) = merged.get(span_idx)
                && idx == first
            {
                let slice = &raw_strs[first..=last];
                let slice_joined = slice.concat();
                let sanitized = self.sanitize_str(&slice_joined, workspace_literal);
                for chunk in redistribute_sanitized_chunks(slice, &sanitized) {
                    out.push(Value::String(chunk));
                }
                idx = last + 1;
                span_idx += 1;
            } else {
                out.push(Value::String(
                    self.sanitize_str(raw_strs[idx], workspace_literal),
                ));
                idx += 1;
            }
        }
        Value::Array(out)
    }

    fn find_split_literal_element_ranges(
        &self,
        joined: &str,
        offsets: &[usize],
    ) -> Vec<(usize, usize)> {
        let mut ranges = Vec::new();
        let mut needles: Vec<&str> = Vec::new();
        for secret in &self.extra_secrets {
            if !secret.is_empty() {
                needles.push(secret.as_str());
            }
        }
        if !self.meta.scratch_provider_home.is_empty() {
            needles.push(self.meta.scratch_provider_home.as_str());
        }
        if !self.meta.scratch_home.is_empty() {
            needles.push(self.meta.scratch_home.as_str());
        }
        if !self.meta.scratch_workspace.is_empty() {
            needles.push(self.meta.scratch_workspace.as_str());
        }
        for path in self.meta.scratch_other_workspaces.values() {
            if !path.is_empty() {
                needles.push(path.as_str());
            }
        }
        if let Some(real_home) = &self.real_home
            && real_home != &self.meta.scratch_home
        {
            needles.push(real_home.as_str());
        }
        for (from_slug, _) in &self.workspace_slug_pairs {
            if !from_slug.is_empty() {
                needles.push(from_slug.as_str());
            }
        }
        if !self.recipe.builder.keep_prompts {
            for prompt in &self.meta.prompts {
                if !prompt.is_empty() {
                    needles.push(prompt.as_str());
                }
            }
        }
        for needle in needles {
            for (start, _) in joined.match_indices(needle) {
                if let Some(pair) = crossing_element_range(start, start + needle.len(), offsets) {
                    ranges.push(pair);
                }
            }
        }
        ranges
    }
}

fn redistribute_sanitized_chunks(raw_strs: &[&str], sanitized: &str) -> Vec<String> {
    let mut offsets = Vec::with_capacity(raw_strs.len() + 1);
    offsets.push(0);
    let mut joined = String::new();
    for s in raw_strs {
        joined.push_str(s);
        offsets.push(joined.len());
    }
    if sanitized == joined || raw_strs.is_empty() {
        return raw_strs.iter().map(|&s| s.to_owned()).collect();
    }

    let mut prefix = 0;
    for (a, b) in joined.chars().zip(sanitized.chars()) {
        if a != b {
            break;
        }
        prefix += a.len_utf8();
    }

    let raw_rem = &joined[prefix..];
    let san_rem = &sanitized[prefix..];
    let mut suffix = 0;
    for (a, b) in raw_rem.chars().rev().zip(san_rem.chars().rev()) {
        if a != b {
            break;
        }
        suffix += a.len_utf8();
    }

    let raw_change_start = prefix;
    let raw_change_end = joined.len() - suffix;
    let replacement = &sanitized[prefix..sanitized.len() - suffix];

    let mut out: Vec<String> = raw_strs.iter().map(|&s| s.to_owned()).collect();
    if raw_change_start == raw_change_end {
        let target = (0..raw_strs.len())
            .find(|&i| offsets[i] <= raw_change_start && raw_change_start < offsets[i + 1])
            .unwrap_or(raw_strs.len() - 1);
        let local = raw_change_start - offsets[target];
        out[target].insert_str(local, replacement);
        return out;
    }

    let first = (0..raw_strs.len())
        .find(|&i| offsets[i] <= raw_change_start && raw_change_start < offsets[i + 1])
        .unwrap_or(0);
    let last_byte = raw_change_end - 1;
    let last = (first..raw_strs.len())
        .find(|&i| offsets[i] <= last_byte && last_byte < offsets[i + 1])
        .unwrap_or(raw_strs.len() - 1);

    if first == last {
        let head = &joined[offsets[first]..raw_change_start];
        let tail = &joined[raw_change_end..offsets[first + 1]];
        out[first] = format!("{head}{replacement}{tail}");
    } else {
        let head = &joined[offsets[first]..raw_change_start];
        let tail = &joined[raw_change_end..offsets[last + 1]];
        out[first] = format!("{head}{replacement}");
        for slot in &mut out[first + 1..last] {
            slot.clear();
        }
        out[last] = tail.to_owned();
    }
    out
}

fn crossing_element_range(start: usize, end: usize, offsets: &[usize]) -> Option<(usize, usize)> {
    if start >= end || offsets.len() < 2 {
        return None;
    }
    let last_byte = end - 1;
    let first = (0..offsets.len() - 1).find(|&e| offsets[e] <= start && start < offsets[e + 1])?;
    let last = (first..offsets.len() - 1)
        .find(|&e| offsets[e] <= last_byte && last_byte < offsets[e + 1])?;
    (first < last).then_some((first, last))
}

pub(crate) fn build_sample_from_raw(
    recipe: &Recipe,
    scenario: &ScenarioRecipe,
    raw_dir: &Path,
    extra_secrets: &[String],
) -> Result<Value> {
    let meta_path = raw_dir.join("meta.json");
    let meta: RawMeta = serde_json::from_str(
        &fs::read_to_string(&meta_path)
            .with_context(|| format!("reading `{}`", meta_path.display()))?,
    )
    .with_context(|| format!("parsing `{}`", meta_path.display()))?;

    let mut events: Vec<RawEvent> = Vec::new();
    let mut had_post_truncate_events = false;
    let events_path = raw_dir.join("events.jsonl");
    if events_path.is_file() {
        let raw_events = fs::read_to_string(&events_path)?;
        for line in raw_events.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let event: RawEvent = serde_json::from_str(trimmed)?;
            if meta.preserve_seq.is_some_and(|limit| event.seq > limit) {
                had_post_truncate_events = true;
                continue;
            }
            events.push(event);
        }
    }
    events.sort_by_key(|ev| ev.seq);

    let mut sanitizer = Sanitizer::new(recipe, scenario, &meta, extra_secrets);
    let t0_ms = events.first().map(|ev| ev.ts_ms).unwrap_or(0);
    let mut last_offset_ms: u32 = 0;
    let next_offset = |ts_ms: i64, last: &mut u32| -> u32 {
        let rel = ts_ms.saturating_sub(t0_ms).max(0);
        let candidate = u32::try_from(rel)
            .unwrap_or(u32::MAX - 100)
            .saturating_add(100);
        let chosen = candidate.max(*last);
        *last = chosen;
        chosen
    };

    let mut transcript_rows_cache: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    load_transcript_files(raw_dir, recipe, &mut transcript_rows_cache)?;
    let mut emitted_transcript_lines: BTreeMap<String, usize> = BTreeMap::new();
    let mut emitted_file_contents: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut emitted_sqlite_tables: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut materialized_provider_paths: BTreeSet<String> = BTreeSet::new();
    let mut last_statusline: Option<Value> = None;

    let mut steps: Vec<Value> = Vec::new();

    for ev in &events {
        let base_offset = next_offset(ev.ts_ms, &mut last_offset_ms);
        let steps_before_pre = steps.len();

        for (rel_path, &line_count) in &ev.transcript_lines {
            emit_transcript_delta(
                &mut sanitizer,
                recipe,
                rel_path,
                line_count,
                base_offset,
                &transcript_rows_cache,
                &mut emitted_transcript_lines,
                &mut materialized_provider_paths,
                &mut steps,
            );
        }

        for snap_rel in &ev.snapshots_saved {
            if let Some((root_tag, file_rel)) = parse_snapshot_rel(snap_rel) {
                let full_snap = raw_dir.join(snap_rel);
                if let Ok(text) = fs::read_to_string(&full_snap) {
                    let clean_rel = sanitizer.sanitize_str(file_rel, false);
                    let clean_content = sanitize_file_content(&mut sanitizer, file_rel, &text);
                    let key = (root_tag.to_owned(), clean_rel.clone());
                    if emitted_file_contents.get(&key).map(String::as_str) != Some(&clean_content) {
                        emitted_file_contents.insert(key, clean_content.clone());
                        if root_tag == "provider_home" {
                            materialized_provider_paths.insert(clean_rel.clone());
                        }
                        steps.push(json!({
                            "kind": "input",
                            "offset_ms": base_offset,
                            "channel": {
                                "type": "file",
                                "root": root_tag,
                                "path": clean_rel,
                                "content": clean_content,
                            }
                        }));
                    }
                }
            }
        }

        if !recipe.builder.sqlite_files.is_empty() {
            for (db_key, snap_rel) in &ev.sqlite_snapshots {
                if let Some((spec, snap_path)) =
                    match_sqlite_snapshot(recipe, raw_dir, db_key, snap_rel)
                {
                    let tables = build_sqlite_tables(
                        &snap_path,
                        spec,
                        scenario.keep_credential,
                        &mut sanitizer,
                    )?;
                    if !tables.is_empty() && emitted_sqlite_tables.get(db_key) != Some(&tables) {
                        emitted_sqlite_tables.insert(db_key.clone(), tables.clone());
                        if spec.root == PathRoot::ProviderHome {
                            materialized_provider_paths.insert(spec.path.clone());
                        }
                        steps.push(json!({
                            "kind": "input",
                            "offset_ms": base_offset,
                            "channel": {
                                "type": "sqlite",
                                "root": path_root_tag(spec.root),
                                "path": spec.path,
                                "tables": tables,
                            }
                        }));
                    }
                }
            }
        }

        let primary_channel = match ev.channel.as_str() {
            "hook" => {
                let event_name = ev.event.as_deref().unwrap_or("unknown");
                let payload = sanitizer.sanitize_value(&ev.payload, None);
                materialize_referenced_transcripts(
                    recipe,
                    &payload,
                    base_offset,
                    &mut materialized_provider_paths,
                    &mut steps,
                );
                Some(json!({
                    "type": "hook",
                    "event": event_name,
                    "payload": payload,
                }))
            }
            "statusline" => {
                let payload = sanitizer.sanitize_value(&ev.payload, None);
                if recipe.builder.dedup_statusline && last_statusline.as_ref() == Some(&payload) {
                    None
                } else {
                    last_statusline = Some(payload.clone());
                    materialize_referenced_transcripts(
                        recipe,
                        &payload,
                        base_offset,
                        &mut materialized_provider_paths,
                        &mut steps,
                    );
                    Some(json!({
                        "type": "statusline",
                        "payload": payload,
                    }))
                }
            }
            "mod" => {
                let payload = sanitizer.sanitize_value(&ev.payload, None);
                materialize_referenced_transcripts(
                    recipe,
                    &payload,
                    base_offset,
                    &mut materialized_provider_paths,
                    &mut steps,
                );
                Some(json!({
                    "type": "mod",
                    "payload": payload,
                }))
            }
            "snapshot" => None,
            _ => None,
        };
        if let Some(channel) = primary_channel {
            let event_offset = if steps.len() > steps_before_pre {
                let next = base_offset.saturating_add(1);
                last_offset_ms = next;
                next
            } else {
                base_offset
            };
            steps.push(json!({
                "kind": "input",
                "offset_ms": event_offset,
                "channel": channel,
            }));
        }
    }

    let final_offset = last_offset_ms.saturating_add(100);
    let allow_post_event_files = meta.files_snapshotted_at_truncate || !had_post_truncate_events;
    let mut max_kept_transcript_lines: BTreeMap<String, usize> = BTreeMap::new();
    for ev in &events {
        for (rel_path, &count) in &ev.transcript_lines {
            let slot = max_kept_transcript_lines
                .entry(rel_path.clone())
                .or_insert(0);
            if count > *slot {
                *slot = count;
            }
        }
    }
    let remaining_transcripts: Vec<(String, usize)> = transcript_rows_cache
        .iter()
        .map(|(k, rows)| {
            let cap = if allow_post_event_files {
                rows.len()
            } else {
                max_kept_transcript_lines.get(k).copied().unwrap_or(0)
            };
            (k.clone(), cap)
        })
        .collect();
    for (rel_path, total) in remaining_transcripts {
        emit_transcript_delta(
            &mut sanitizer,
            recipe,
            &rel_path,
            total,
            final_offset,
            &transcript_rows_cache,
            &mut emitted_transcript_lines,
            &mut materialized_provider_paths,
            &mut steps,
        );
    }

    emit_static_files(
        raw_dir,
        recipe,
        allow_post_event_files,
        &mut sanitizer,
        final_offset,
        &mut emitted_file_contents,
        &mut steps,
    )?;

    if allow_post_event_files {
        emit_final_sqlite_if_unemitted(
            raw_dir,
            recipe,
            scenario,
            &mut sanitizer,
            final_offset,
            &mut steps,
        )?;
    }

    emit_probes(
        raw_dir,
        meta.preserve_probes,
        &mut sanitizer,
        final_offset.saturating_add(100),
        &mut steps,
    )?;

    if steps.is_empty() {
        bail!(
            "raw capture in `{}` produced zero sample input steps",
            raw_dir.display()
        );
    }

    let citation = build_citation(recipe, scenario, &meta);
    let clock_epoch = format!("{}T00:00:00Z", meta.captured_date);
    let workspace = scenario
        .db_workspace
        .clone()
        .unwrap_or_else(|| recipe.builder.workspace.clone());

    Ok(json!({
        "adapter": meta.adapter,
        "version": meta.version,
        "scenario": meta.scenario,
        "provenance": "captured",
        "citation": citation,
        "clock_epoch": clock_epoch,
        "workspace": workspace,
        "steps": steps,
    }))
}

fn build_citation(recipe: &Recipe, scenario: &ScenarioRecipe, meta: &RawMeta) -> String {
    let anchors = if !scenario.citation_anchors.is_empty() {
        &scenario.citation_anchors
    } else {
        &recipe.default_citation_anchors
    };
    let doc_part = if anchors.is_empty() {
        recipe.citation_doc.clone()
    } else {
        format!("{} ({})", recipe.citation_doc, anchors.join(", "))
    };
    let note_part = scenario
        .citation_note
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    format!(
        "{doc_part}; {} {} live capture dated {}{note_part}.",
        recipe.display_name, meta.version, meta.captured_date
    )
}

fn load_transcript_files(
    raw_dir: &Path,
    recipe: &Recipe,
    cache: &mut BTreeMap<String, Vec<Value>>,
) -> Result<()> {
    let root = raw_dir.join("files/provider_home");
    if !root.is_dir() {
        return Ok(());
    }
    for pattern in &recipe.builder.transcript_globs {
        let full = root.join(pattern);
        let Ok(paths) = glob::glob(&full.to_string_lossy()) else {
            continue;
        };
        for entry in paths.flatten() {
            if !entry.is_file() {
                continue;
            }
            let Ok(rel) = entry.strip_prefix(&root) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if cache.contains_key(&rel_str) {
                continue;
            }
            let text = read_jsonl_text(&entry)?;
            let mut rows = Vec::new();
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    rows.push(val);
                }
            }
            cache.insert(rel_str, rows);
        }
    }
    Ok(())
}

fn transcript_channel_type(recipe: &Recipe) -> &'static str {
    match recipe.builder.transcript_channel {
        TranscriptChannelKind::Transcript => "transcript",
        TranscriptChannelKind::SessionFile => "session_file",
    }
}

fn materialize_referenced_transcripts(
    recipe: &Recipe,
    payload: &Value,
    offset_ms: u32,
    materialized: &mut BTreeSet<String>,
    steps: &mut Vec<Value>,
) {
    let channel_type = transcript_channel_type(recipe);
    for field in ["transcript_path", "transcriptPath"] {
        let Some(raw) = payload.get(field).and_then(Value::as_str) else {
            continue;
        };
        let Some(clean_rel) = raw.strip_prefix("{{provider_home}}/") else {
            continue;
        };
        if clean_rel.is_empty() || !materialized.insert(clean_rel.to_owned()) {
            continue;
        }
        steps.push(json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": {
                "type": channel_type,
                "path": clean_rel,
                "rows": [],
            }
        }));
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper carries sanitizer, recipe, cursor maps, and output step vector"
)]
fn emit_transcript_delta(
    sanitizer: &mut Sanitizer<'_>,
    recipe: &Recipe,
    rel_path: &str,
    up_to_line: usize,
    offset_ms: u32,
    cache: &BTreeMap<String, Vec<Value>>,
    emitted: &mut BTreeMap<String, usize>,
    materialized: &mut BTreeSet<String>,
    steps: &mut Vec<Value>,
) {
    let Some(all_rows) = cache.get(rel_path) else {
        return;
    };
    let already = *emitted.get(rel_path).unwrap_or(&0);
    let end = up_to_line.min(all_rows.len());
    if end <= already {
        return;
    }
    let clean_rows: Vec<Value> = all_rows[already..end]
        .iter()
        .map(|row| sanitizer.sanitize_value(row, None))
        .collect();
    emitted.insert(rel_path.to_owned(), end);
    let channel_type = transcript_channel_type(recipe);
    let normalized_path = rel_path
        .strip_suffix(".zstd")
        .or_else(|| rel_path.strip_suffix(".zst"))
        .unwrap_or(rel_path);
    let clean_path = sanitizer.sanitize_str(normalized_path, false);
    materialized.insert(clean_path.clone());
    steps.push(json!({
        "kind": "input",
        "offset_ms": offset_ms,
        "channel": {
            "type": channel_type,
            "path": clean_path,
            "rows": clean_rows,
        }
    }));
}

fn emit_static_files(
    raw_dir: &Path,
    recipe: &Recipe,
    include_provider_files: bool,
    sanitizer: &mut Sanitizer<'_>,
    offset_ms: u32,
    emitted: &mut BTreeMap<(String, String), String>,
    steps: &mut Vec<Value>,
) -> Result<()> {
    let files_dir = raw_dir.join("files");
    for root in [PathRoot::ProviderHome, PathRoot::Home, PathRoot::Workspace] {
        let tag = path_root_tag(root);
        let root_dir = files_dir.join(tag);
        let staged_dir = raw_dir.join("staged_files").join(tag);
        if (!include_provider_files || !root_dir.is_dir()) && !staged_dir.is_dir() {
            continue;
        }
        let mut matched_paths: BTreeSet<PathBuf> = BTreeSet::new();
        if include_provider_files && root_dir.is_dir() {
            for pattern in &recipe.builder.file_globs {
                let full = root_dir.join(pattern);
                if let Ok(paths) = glob::glob(&full.to_string_lossy()) {
                    for entry in paths.flatten() {
                        if entry.is_file() {
                            matched_paths.insert(entry);
                        }
                    }
                }
            }
        }
        if staged_dir.is_dir() {
            collect_all_files(&staged_dir, &mut matched_paths);
        }
        for entry in matched_paths {
            let rel = entry
                .strip_prefix(&root_dir)
                .or_else(|_| entry.strip_prefix(&staged_dir))
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"));
            let Some(rel_str) = rel else {
                continue;
            };
            let Ok(text) = fs::read_to_string(&entry) else {
                continue;
            };
            let clean_rel = sanitizer.sanitize_str(&rel_str, false);
            let clean_content = sanitize_file_content(sanitizer, &rel_str, &text);
            let key = (tag.to_owned(), clean_rel.clone());
            if emitted.get(&key).map(String::as_str) == Some(&clean_content) {
                continue;
            }
            emitted.insert(key, clean_content.clone());
            steps.push(json!({
                "kind": "input",
                "offset_ms": offset_ms,
                "channel": {
                    "type": "file",
                    "root": tag,
                    "path": clean_rel,
                    "content": clean_content,
                }
            }));
        }
    }
    Ok(())
}

fn sanitize_file_content(sanitizer: &mut Sanitizer<'_>, rel_path: &str, text: &str) -> String {
    if rel_path.ends_with(".json")
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
    {
        let clean = sanitizer.sanitize_value(&parsed, None);
        if let Ok(serialized) = serde_json::to_string(&clean) {
            return serialized;
        }
    }
    sanitizer.sanitize_str(text, false)
}

fn emit_final_sqlite_if_unemitted(
    raw_dir: &Path,
    recipe: &Recipe,
    scenario: &ScenarioRecipe,
    sanitizer: &mut Sanitizer<'_>,
    offset_ms: u32,
    steps: &mut Vec<Value>,
) -> Result<()> {
    let has_sqlite = steps.iter().any(|s| s["channel"]["type"] == "sqlite");
    if has_sqlite {
        return Ok(());
    }
    for spec in &recipe.builder.sqlite_files {
        let tag = path_root_tag(spec.root);
        let candidate = raw_dir.join("files").join(tag).join(&spec.path);
        if !candidate.is_file() {
            continue;
        }
        let tables = build_sqlite_tables(&candidate, spec, scenario.keep_credential, sanitizer)?;
        if !tables.is_empty() {
            steps.push(json!({
                "kind": "input",
                "offset_ms": offset_ms,
                "channel": {
                    "type": "sqlite",
                    "root": tag,
                    "path": spec.path,
                    "tables": tables,
                }
            }));
        }
    }
    Ok(())
}

fn emit_probes(
    raw_dir: &Path,
    preserve_probes: Option<usize>,
    sanitizer: &mut Sanitizer<'_>,
    offset_ms: u32,
    steps: &mut Vec<Value>,
) -> Result<()> {
    let probes_dir = raw_dir.join("probes");
    if !probes_dir.is_dir() {
        return Ok(());
    }
    let mut probe_files: Vec<PathBuf> = fs::read_dir(&probes_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    probe_files.sort();
    for path in probe_files {
        if let Some(limit) = preserve_probes
            && let Some(idx) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix("probe-"))
                .and_then(|s| s.parse::<usize>().ok())
            && idx > limit
        {
            continue;
        }
        let raw = fs::read_to_string(&path)?;
        let probe: RawProbe = serde_json::from_str(&raw)?;
        let response = match probe.transport.as_str() {
            "http" => {
                let url = sanitizer.sanitize_str(probe.url.as_deref().unwrap_or(""), false);
                let body = sanitizer.sanitize_str(probe.body.as_deref().unwrap_or(""), false);
                json!({
                    "transport": "http",
                    "url": url,
                    "status": probe.status.unwrap_or(200),
                    "body": body,
                })
            }
            "subprocess" => {
                let program = sanitizer.sanitize_str(probe.program.as_deref().unwrap_or(""), false);
                let args: Vec<String> = probe
                    .args
                    .iter()
                    .map(|a| sanitizer.sanitize_str(a, false))
                    .collect();
                let stdout = sanitizer.sanitize_str(probe.stdout.as_deref().unwrap_or(""), false);
                let stderr = sanitizer.sanitize_str(probe.stderr.as_deref().unwrap_or(""), false);
                json!({
                    "transport": "subprocess",
                    "program": program,
                    "args": args,
                    "exit_code": probe.exit_code.unwrap_or(0),
                    "stdout": stdout,
                    "stderr": stderr,
                })
            }
            other => bail!("unsupported raw probe transport `{other}`"),
        };
        steps.push(json!({
            "kind": "input",
            "offset_ms": offset_ms,
            "channel": {
                "type": "probe_response",
                "response": response,
            }
        }));
    }
    Ok(())
}

fn parse_snapshot_rel(snap_rel: &str) -> Option<(&str, &str)> {
    let rest = snap_rel.strip_prefix("snapshots/")?;
    let (_, after_seq) = rest.split_once('/')?;
    let (root_tag, file_rel) = after_seq.split_once('/')?;
    match root_tag {
        "provider_home" | "home" | "workspace" => Some((root_tag, file_rel)),
        _ => None,
    }
}

fn match_sqlite_snapshot<'a>(
    recipe: &'a Recipe,
    raw_dir: &Path,
    db_key: &str,
    snap_rel: &str,
) -> Option<(&'a SqliteBuilderSpec, PathBuf)> {
    let (root_tag, rel) = db_key.split_once(':')?;
    let spec = recipe
        .builder
        .sqlite_files
        .iter()
        .find(|s| path_root_tag(s.root) == root_tag && s.path == rel)?;
    let full = raw_dir.join(snap_rel);
    full.is_file().then_some((spec, full))
}

fn build_sqlite_tables(
    db_path: &Path,
    spec: &SqliteBuilderSpec,
    keep_credential: bool,
    sanitizer: &mut Sanitizer<'_>,
) -> Result<Map<String, Value>> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening sqlite snapshot `{}`", db_path.display()))?;

    let mut stmt = conn.prepare(
        "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND sql IS NOT NULL ORDER BY name",
    )?;
    let schema_rows: Vec<(String, String)> = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    let mut tables = Map::new();
    for (name, ddl) in schema_rows {
        let is_cred = spec.credential_table.as_deref() == Some(name.as_str());
        if is_cred && !keep_credential {
            continue;
        }
        if !spec.include_tables.is_empty()
            && !spec.include_tables.iter().any(|t| t == &name)
            && !(is_cred && keep_credential)
        {
            continue;
        }

        let mut col_stmt = conn.prepare(&format!("PRAGMA table_info(\"{name}\")"))?;
        let columns: Vec<String> = col_stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if columns.is_empty() {
            continue;
        }

        let col_list = columns
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let mut data_stmt = conn.prepare(&format!("SELECT {col_list} FROM \"{name}\""))?;
        let mut rows_out = Vec::new();
        let mut rows = data_stmt.query([])?;
        while let Some(row) = rows.next()? {
            let mut obj = Map::new();
            for (idx, col) in columns.iter().enumerate() {
                let raw_val: rusqlite::types::Value = row.get(idx)?;
                let ws_literal = spec.workspace_literal_columns.iter().any(|c| c == col);
                let is_json_col = spec.json_columns.iter().any(|c| c == col);
                let json_val = match raw_val {
                    rusqlite::types::Value::Null => Value::Null,
                    rusqlite::types::Value::Integer(n) => json!(n),
                    rusqlite::types::Value::Real(f) => json!(f),
                    rusqlite::types::Value::Blob(bytes) => Value::String(hex::encode(bytes)),
                    rusqlite::types::Value::Text(text) => {
                        if is_json_col && let Ok(mut parsed) = serde_json::from_str::<Value>(&text)
                        {
                            if is_cred {
                                redact_credential_json(&mut parsed);
                            }
                            sanitizer.sanitize_value(&parsed, None)
                        } else if is_cred {
                            Value::String(sanitizer.sanitize_str(&text, false))
                        } else {
                            Value::String(sanitizer.sanitize_str(&text, ws_literal))
                        }
                    }
                };
                obj.insert(col.clone(), json_val);
            }
            rows_out.push(Value::Object(obj));
        }

        tables.insert(
            name,
            json!({
                "ddl": ddl,
                "rows": rows_out,
            }),
        );
    }

    Ok(tables)
}

fn redact_credential_json(val: &mut Value) {
    match val {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                let lower = k.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "access"
                        | "refresh"
                        | "token"
                        | "access_token"
                        | "refresh_token"
                        | "api_key"
                        | "key"
                        | "secret"
                ) && v.is_string()
                {
                    *v = Value::String(format!("redacted-sample-{lower}"));
                } else {
                    redact_credential_json(v);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_credential_json(item);
            }
        }
        _ => {}
    }
}

fn collect_all_files(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_all_files(&path, out);
        } else if path.is_file() {
            out.insert(path);
        }
    }
}

fn is_uuid_slice(bytes: &[u8]) -> bool {
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

pub(crate) fn scrub_diagnostic_text(text: &str, extra_secrets: &[String]) -> String {
    let mut s = text.to_owned();
    for secret in extra_secrets {
        if !secret.is_empty() && s.contains(secret.as_str()) {
            s = s.replace(secret.as_str(), "<REDACTED_SECRET>");
        }
    }
    scrub_markers(&s)
}

fn scrub_markers(input: &str) -> String {
    let mut s = scrub_bearer_and_tokens(input);
    s = scrub_emails_and_at(&s);
    s = scrub_remaining_host_paths(&s);
    s = scrub_ls_long_lines(&s);
    s
}

fn scrub_bearer_and_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with("Bearer ") {
            out.push_str("<REDACTED_BEARER>");
            i += "Bearer ".len();
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'"'
                && bytes[i] != b'\''
            {
                i += 1;
            }
            continue;
        }
        if input[i..].starts_with("ghp_") {
            out.push_str("<REDACTED_GHP>");
            i += 4;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            continue;
        }
        if input[i..].starts_with("sk-")
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_'))
        {
            out.push_str("<REDACTED_KEY>");
            i += 3;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            continue;
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn scrub_emails_and_at(input: &str) -> String {
    let mut lines = Vec::new();
    for line in input.split('\n') {
        if is_unified_diff_hunk(line) {
            lines.push(line.to_owned());
            continue;
        }
        let bytes = line.as_bytes();
        let mut out = String::with_capacity(line.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'@' {
                let mut left = out.len();
                while left > 0 {
                    let b = out.as_bytes()[left - 1];
                    if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-') {
                        left -= 1;
                    } else {
                        break;
                    }
                }
                let mut right = i + 1;
                while right < bytes.len() {
                    let b = bytes[right];
                    if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-') {
                        right += 1;
                    } else {
                        break;
                    }
                }
                let domain = &line[i + 1..right];
                if left < out.len() && domain.contains('.') && domain.len() >= 3 {
                    out.truncate(left);
                    out.push_str("<REDACTED_EMAIL>");
                    i = right;
                } else {
                    out.push_str("_at_");
                    i += 1;
                }
                continue;
            }
            if let Some(ch) = line[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        lines.push(out);
    }
    lines.join("\n")
}

fn is_unified_diff_hunk(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("@@ -") else {
        return false;
    };
    let Some((header, tail)) = rest.split_once(" @@") else {
        return false;
    };
    header.contains(" +") && !tail.contains('@')
}

fn scrub_remaining_host_paths(input: &str) -> String {
    let mut out = input.to_owned();
    for prefix in ["/home/", "/Users/", "/tmp/", "C:\\"] {
        while let Some(pos) = out.find(prefix) {
            let mut end = pos + prefix.len();
            let bytes = out.as_bytes();
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !matches!(bytes[end], b'"' | b'\'' | b')' | b']' | b'}' | b',')
            {
                end += 1;
            }
            let replacement = match prefix {
                "/home/" | "/Users/" => "{{home}}/redacted",
                "/tmp/" => "{{workspace}}/tmp",
                _ => "{{workspace}}/redacted",
            };
            out.replace_range(pos..end, replacement);
        }
    }
    out
}

fn is_ls_mode(token: &str) -> bool {
    let bytes = token.as_bytes();
    let core = match bytes.len() {
        10 => bytes,
        11 if matches!(bytes[10], b'+' | b'.') => &bytes[..10],
        _ => return false,
    };
    matches!(core[0], b'-' | b'd' | b'l' | b'b' | b'c' | b'p' | b's')
        && matches!(core[1], b'r' | b'-')
        && matches!(core[2], b'w' | b'-')
        && matches!(core[3], b'x' | b's' | b'S' | b'-')
        && matches!(core[4], b'r' | b'-')
        && matches!(core[5], b'w' | b'-')
        && matches!(core[6], b'x' | b's' | b'S' | b'-')
        && matches!(core[7], b'r' | b'-')
        && matches!(core[8], b'w' | b'-')
        && matches!(core[9], b'x' | b't' | b'T' | b'-')
}

fn is_ls_size(token: &str) -> bool {
    let body = token
        .strip_suffix(|ch: char| matches!(ch, 'B' | 'K' | 'M' | 'G' | 'T' | 'P' | 'E'))
        .unwrap_or(token);
    let mut parts = body.split('.');
    let Some(whole) = parts.next() else {
        return false;
    };
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    match (parts.next(), parts.next()) {
        (None, None) => true,
        (Some(frac), None) => !frac.is_empty() && frac.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

struct LsUnsanitizedSpans {
    owner: (usize, usize),
    group: (usize, usize),
}

fn token_ends_with_ls_mode(token: &str) -> bool {
    if is_ls_mode(token) {
        return true;
    }
    let bytes = token.as_bytes();
    for mode_len in [11usize, 10] {
        if bytes.len() > mode_len {
            let start = bytes.len() - mode_len;
            if bytes[start - 1] != b'-'
                && is_ls_mode(&token[start..])
                && bytes[start + 1..start + 10].iter().any(|&b| b != b'-')
            {
                return true;
            }
        }
    }
    false
}

fn ls_line_unsanitized_spans(line: &str) -> Option<LsUnsanitizedSpans> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let start = pos;
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        spans.push((start, pos));
    }
    for window in spans.windows(5) {
        let mode = &line[window[0].0..window[0].1];
        let links = &line[window[1].0..window[1].1];
        let owner = &line[window[2].0..window[2].1];
        let group = &line[window[3].0..window[3].1];
        let size = &line[window[4].0..window[4].1];
        if !token_ends_with_ls_mode(mode)
            || !links.bytes().all(|b| b.is_ascii_digit())
            || !is_ls_size(size)
        {
            continue;
        }
        if !matches!(owner, "user" | "root") || !matches!(group, "user" | "root") {
            return Some(LsUnsanitizedSpans {
                owner: window[2],
                group: window[3],
            });
        }
    }
    None
}

fn scrub_ls_long_lines(input: &str) -> String {
    let mut changed = false;
    let lines: Vec<String> = input
        .split('\n')
        .map(|line| {
            if let Some(ls) = ls_line_unsanitized_spans(line) {
                changed = true;
                let mut rebuilt = line.to_owned();
                if !matches!(&line[ls.group.0..ls.group.1], "user" | "root") {
                    rebuilt.replace_range(ls.group.0..ls.group.1, "user");
                }
                if !matches!(&line[ls.owner.0..ls.owner.1], "user" | "root") {
                    rebuilt.replace_range(ls.owner.0..ls.owner.1, "user");
                }
                rebuilt
            } else {
                line.to_owned()
            }
        })
        .collect();
    if changed {
        lines.join("\n")
    } else {
        input.to_owned()
    }
}

#[cfg(test)]
mod tests;
