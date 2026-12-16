//! Non-destructive DeepSeek (`dsh-tui`) Cordis plugin installer and engine version gate.
//!
//! Writes RimZ's observation-only plugin to `$DSH_HOME/profiles/dsh-tui/rimz.mjs`
//! and registers it via an `insert` entry in `$DSH_HOME/profiles/dsh-tui/cordis.patch.yml`.
//! Never creates `profiles/dsh-tui/package.json` so `dsh-tui` still runs its own
//! first-run profile bootstrap when the user launches it for the first time.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use semver::Version;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_saphyr::granit_parser::{Event, Parser, StructureStyle};
use serde_saphyr::{DuplicateKeyPolicy, MergeKeyPolicy, NonFiniteFloatPolicy, Options, Tagged};

use crate::agents::managed_source::{ManagedIntegration, file_is_rimz_managed};
use crate::agents::provider_file;
use crate::agents::version::probe_semver_version;
use crate::agents::yaml_splice::{
    comments_and_blank_lines_only, event_is_forbidden_yaml, extend_span_to_line_end,
    marker_byte_offset,
};
use crate::agents::{
    AgentErr, AgentSpec, HookInstallFilePreview, HookInstallFileReport, HookInstallOptions,
    HookInstallPreview, HookInstallReport, HookPreflightErr, HookUninstallReport, Result,
};

use super::{DSH_HOME_FIX, DshHome, classify_dsh_home};

pub(super) const PLUGIN_SOURCE: &str = include_str!("plugin.mjs");
pub(super) const PLUGIN_ID: &str = "rimz-deepseek";
pub(super) const MIN_ENGINE_VERSION: &str = "0.2.2-rc.5";

pub(super) static MANAGED_INTEGRATION: DeepSeekManagedIntegration = DeepSeekManagedIntegration;

pub(super) struct DeepSeekManagedIntegration;

struct DeepSeekPaths {
    plugin: PathBuf,
    patch: PathBuf,
    global_patch: PathBuf,
}

impl ManagedIntegration for DeepSeekManagedIntegration {
    fn install(
        &self,
        env: &BTreeMap<String, String>,
        options: HookInstallOptions,
    ) -> Result<HookInstallReport> {
        let preview = self.preview(env, options)?;
        let plugin_file = &preview.files[0];
        let patch_file = &preview.files[1];
        // Write the plugin before referencing it from cordis.patch.yml so a concurrent
        // dsh boot never sees a dangling insert path.
        if plugin_file.original.as_deref() != Some(plugin_file.candidate.as_str()) {
            provider_file::write_bytes(&plugin_file.path, plugin_file.candidate.as_bytes())?;
        }
        if patch_file.original.as_deref() != Some(patch_file.candidate.as_str()) {
            provider_file::write_bytes(&patch_file.path, patch_file.candidate.as_bytes())?;
        }
        Ok(HookInstallReport {
            plugin_dir: None,
            agent: "deepseek",
            files: preview
                .files
                .into_iter()
                .map(|file| HookInstallFileReport {
                    path: file.path,
                    existed: file.existed,
                })
                .collect(),
            installed_events: preview.planned_events,
        })
    }

    fn preview(
        &self,
        env: &BTreeMap<String, String>,
        _options: HookInstallOptions,
    ) -> Result<HookInstallPreview> {
        if let Some(reason) = version_blocker(env) {
            return Err(AgentErr::Install {
                agent: "deepseek",
                reason,
            });
        }
        let paths = resolve_paths(env)?;
        let plugin_original = read_regular_optional(&paths.plugin)?;
        if let Some(existing) = plugin_original.as_deref()
            && !file_is_rimz_managed(existing)
        {
            return Err(AgentErr::Install {
                agent: "deepseek",
                reason: format!(
                    "{} exists and is not managed by RimZ; move or remove it before running `rimz hooks install deepseek`",
                    paths.plugin.display()
                ),
            });
        }
        let patch_original = read_regular_optional(&paths.patch)?;
        let patch_text = patch_original.as_deref().unwrap_or_default();
        let parsed = PatchFile::parse_editable(patch_text, &paths.patch)?;
        let patch_candidate = parsed.render_install(patch_text, &paths.plugin, &paths.patch)?;
        Ok(HookInstallPreview {
            agent: "deepseek",
            files: vec![
                HookInstallFilePreview {
                    path: paths.plugin,
                    existed: plugin_original.is_some(),
                    original: plugin_original,
                    candidate: PLUGIN_SOURCE.to_owned(),
                },
                HookInstallFilePreview {
                    path: paths.patch,
                    existed: patch_original.is_some(),
                    original: patch_original,
                    candidate: patch_candidate,
                },
            ],
            planned_events: planned_event_names(),
            status_line_change: None,
            plugin_dir: None,
        })
    }

    fn uninstall(&self, env: &BTreeMap<String, String>) -> Result<HookUninstallReport> {
        let paths = resolve_paths(env)?;
        let mut removed_any = false;

        // Remove the patch reference before deleting rimz.mjs so a live dsh boot
        // never attempts to import a missing plugin file.
        let mut patch_report = None;
        if let Some(patch_original) = read_regular_optional(&paths.patch)? {
            let parsed = PatchFile::parse_editable(&patch_original, &paths.patch)?;
            let (candidate, removed) = parsed.render_uninstall(&patch_original, &paths.patch)?;
            if removed {
                provider_file::write_bytes(&paths.patch, candidate.as_bytes())?;
                removed_any = true;
            }
            patch_report = Some(HookInstallFileReport {
                path: paths.patch,
                existed: true,
            });
        }

        let mut plugin_report = None;
        if let Some(plugin_original) = read_regular_optional(&paths.plugin)?
            && file_is_rimz_managed(&plugin_original)
        {
            provider_file::remove_file(&paths.plugin)?;
            removed_any = true;
            plugin_report = Some(HookInstallFileReport {
                path: paths.plugin,
                existed: true,
            });
        }

        // Report in install order, plugin first: the renderer labels the first
        // file as the hooks file.
        Ok(HookUninstallReport {
            agent: "deepseek",
            files: plugin_report.into_iter().chain(patch_report).collect(),
            removed_events: if removed_any {
                planned_event_names()
            } else {
                Vec::new()
            },
        })
    }

    fn installed(&self, env: &BTreeMap<String, String>) -> bool {
        let Ok(paths) = resolve_paths(env) else {
            return false;
        };
        let plugin_ok = read_regular_optional(&paths.plugin)
            .ok()
            .flatten()
            .is_some_and(|content| file_is_rimz_managed(&content));
        if !plugin_ok {
            return false;
        }
        let Ok(Some(patch_original)) = read_regular_optional(&paths.patch) else {
            return false;
        };
        let Some(items) = parse_semantic_items(&patch_original) else {
            return false;
        };
        has_exact_insert(&items, &paths.plugin)
    }

    fn managed_artifacts_present(&self, env: &BTreeMap<String, String>) -> bool {
        let Ok(paths) = resolve_paths(env) else {
            return false;
        };
        if read_regular_optional(&paths.plugin)
            .ok()
            .flatten()
            .is_some_and(|content| file_is_rimz_managed(&content))
        {
            return true;
        }
        read_regular_optional(&paths.patch)
            .ok()
            .flatten()
            .and_then(|text| parse_semantic_items(&text))
            .is_some_and(|items| has_any_rimz_insert(&items))
    }

    fn outdated_files(
        &self,
        env: &BTreeMap<String, String>,
        _options: HookInstallOptions,
    ) -> Vec<PathBuf> {
        if !self.managed_artifacts_present(env) {
            return Vec::new();
        }
        let Ok(paths) = resolve_paths(env) else {
            return Vec::new();
        };
        let mut outdated = Vec::new();
        match read_regular_optional(&paths.plugin) {
            Ok(Some(content)) if file_is_rimz_managed(&content) && content != PLUGIN_SOURCE => {
                outdated.push(paths.plugin.clone());
            }
            Ok(None) => outdated.push(paths.plugin.clone()),
            _ => {}
        }
        if let Ok(patch_original) = read_regular_optional(&paths.patch)
            && let patch_text = patch_original.as_deref().unwrap_or_default()
            && let Ok(parsed) = PatchFile::parse_editable(patch_text, &paths.patch)
            && let Ok(candidate) = parsed.render_install(patch_text, &paths.plugin, &paths.patch)
            && patch_original.as_deref() != Some(candidate.as_str())
        {
            outdated.push(paths.patch);
        }
        outdated
    }

    fn wiring_input_paths(
        &self,
        _spec: &AgentSpec,
        _env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        // DeepSeek declares LocalSessionDiscovery::FullScan, so pane admission
        // does not depend on provider hook files (matching ManagedSource::wiring_input_paths).
        Vec::new()
    }

    fn install_blocker(&self, env: &BTreeMap<String, String>) -> Option<String> {
        self.preview(env, HookInstallOptions::default())
            .err()
            .map(|error| error.to_string())
    }

    fn hooks_disabled(&self, env: &BTreeMap<String, String>) -> Option<HookPreflightErr> {
        if let DshHome::Invalid { raw, reason } = classify_dsh_home(env) {
            return Some(HookPreflightErr::HooksDisabled {
                reason: format!("invalid DSH_HOME `{raw}`: {reason}"),
                fix: DSH_HOME_FIX.to_owned(),
            });
        }
        let paths = resolve_paths(env).ok()?;
        let mut state = EffectiveState::default();
        // dsh applies profile patches first, then global $DSH_HOME/cordis.patch.yml.
        for path in [&paths.patch, &paths.global_patch] {
            let Ok(Some(text)) = read_regular_optional(path) else {
                continue;
            };
            let Some(items) = parse_semantic_items(&text) else {
                continue;
            };
            state.apply_layer(&items, path);
        }
        let disabled_by = state.rimz.and_then(|rimz| rimz.disabled_by)?;
        Some(HookPreflightErr::HooksDisabled {
            reason: format!(
                "DeepSeek plugin `{PLUGIN_ID}` is disabled in {}",
                disabled_by.display()
            ),
            fix: format!(
                "remove `disabled: true` for `{PLUGIN_ID}` in {} and restart DeepSeek",
                disabled_by.display()
            ),
        })
    }
}

pub(super) fn plugin_path(home: &Path) -> PathBuf {
    home.join("profiles/dsh-tui/rimz.mjs")
}

pub(super) fn patch_path(home: &Path) -> PathBuf {
    home.join("profiles/dsh-tui/cordis.patch.yml")
}

fn resolve_paths(env: &BTreeMap<String, String>) -> Result<DeepSeekPaths> {
    let home = match classify_dsh_home(env) {
        DshHome::Valid(path) => path,
        DshHome::Invalid { raw, reason } => {
            return Err(AgentErr::Install {
                agent: "deepseek",
                reason: format!("invalid DSH_HOME `{raw}`: {reason}; {DSH_HOME_FIX}"),
            });
        }
        DshHome::UnsetNoHome => {
            return Err(AgentErr::Install {
                agent: "deepseek",
                reason: "$HOME is not set; cannot resolve ~/.dsh/profiles/dsh-tui/cordis.patch.yml"
                    .into(),
            });
        }
    };
    Ok(DeepSeekPaths {
        plugin: plugin_path(&home),
        patch: patch_path(&home),
        global_patch: home.join("cordis.patch.yml"),
    })
}

fn version_blocker(env: &BTreeMap<String, String>) -> Option<String> {
    let dsh_path = match env.get("PATH") {
        Some(path) if path.is_empty() => return None,
        Some(path) => crate::utils::env::which_in("dsh", Some(path), Some(Path::new("."))).ok()?,
        None => crate::utils::env::which("dsh").ok()?,
    };
    let found = probe_semver_version(&dsh_path)?;
    let min = Version::parse(MIN_ENGINE_VERSION).expect("valid MIN_ENGINE_VERSION constant");
    (found < min).then(|| {
        format!(
            "DeepSeek dsh {found} is older than {MIN_ENGINE_VERSION}, the oldest engine release RimZ's DeepSeek plugin supports; upgrade @deepseek-ai/dsh"
        )
    })
}

fn planned_event_names() -> Vec<String> {
    super::DEEPSEEK_HOOKS
        .iter()
        .map(|hook| hook.event.to_owned())
        .collect()
}

fn read_regular_optional(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            fs::read_to_string(path)
                .map(Some)
                .map_err(|source| AgentErr::InstallIo {
                    agent: "deepseek",
                    path: path.to_path_buf(),
                    source,
                })
        }
        Ok(_) => Err(AgentErr::Install {
            agent: "deepseek",
            reason: format!(
                "{} is not a regular file; refusing to edit it",
                path.display()
            ),
        }),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(AgentErr::InstallIo {
            agent: "deepseek",
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn patch_refusal(path: &Path) -> AgentErr {
    AgentErr::Install {
        agent: "deepseek",
        reason: format!(
            "cannot safely edit this YAML; edit {} by hand: add a block-sequence `- insert:` entry for `{PLUGIN_ID}` (no multi-document streams, non-empty flow sequences, or anchors/aliases/tags on the root sequence or `{PLUGIN_ID}` items)",
            path.display()
        ),
    }
}

fn semantic_options() -> Options {
    let mut opts = Options::default();
    // Leave reject_unsupported_tags false so sibling !!js/* and !custom tags parse.
    opts.duplicate_keys = DuplicateKeyPolicy::PassThrough;
    opts.merge_keys = MergeKeyPolicy::AsOrdinary;
    opts.strict_booleans = true;
    opts.ignore_binary_tag_for_string = true;
    opts.non_finite_float_policy = NonFiniteFloatPolicy::AsString;
    opts
}

fn parse_semantic_items(text: &str) -> Option<Vec<SemanticItem>> {
    if comments_and_blank_lines_only(text) {
        return Some(Vec::new());
    }
    serde_saphyr::from_str_with_options(text, semantic_options()).ok()
}

#[derive(Clone, Copy, Default)]
enum FieldBool {
    #[default]
    Absent,
    Literal(bool),
    NonLiteral,
}

impl FieldBool {
    fn as_literal(self) -> Option<bool> {
        match self {
            Self::Literal(flag) => Some(flag),
            Self::Absent | Self::NonLiteral => None,
        }
    }
}

struct SemanticMap {
    id: Option<String>,
    name: Option<String>,
    disabled: FieldBool,
    group: Option<bool>,
    insert: Option<Vec<SemanticItem>>,
    config: Option<Vec<SemanticItem>>,
    key_count: usize,
    strict_keys: bool,
    only_rimz_keys: bool,
    mentions_rimz: bool,
}

enum SemanticItem {
    Map(SemanticMap),
    Other { mentions_rimz: bool },
}

impl SemanticItem {
    fn as_map(&self) -> Option<&SemanticMap> {
        match self {
            Self::Map(map) => Some(map),
            Self::Other { .. } => None,
        }
    }

    fn mentions_rimz(&self) -> bool {
        match self {
            Self::Map(map) => map.mentions_rimz,
            Self::Other { mentions_rimz } => *mentions_rimz,
        }
    }
}

enum RawValue {
    Str(String),
    Bool(bool),
    Seq(Vec<SemanticItem>),
    Map(SemanticMap),
    Other,
}

impl RawValue {
    fn mentions_rimz(&self) -> bool {
        match self {
            Self::Seq(items) => items.iter().any(SemanticItem::mentions_rimz),
            Self::Map(map) => map.mentions_rimz,
            Self::Str(_) | Self::Bool(_) | Self::Other => false,
        }
    }
}

impl<'de> Deserialize<'de> for RawValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct RawVisitor;

        impl<'de> Visitor<'de> for RawVisitor {
            type Value = RawValue;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any YAML node")
            }

            fn visit_bool<E>(self, v: bool) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Bool(v))
            }

            fn visit_char<E>(self, v: char) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Str(v.to_string()))
            }

            fn visit_str<E>(self, v: &str) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Str(v.to_owned()))
            }

            fn visit_string<E>(self, v: String) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Str(v))
            }

            fn visit_none<E>(self) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Other)
            }

            fn visit_unit<E>(self) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Other)
            }

            fn visit_some<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> std::result::Result<RawValue, D::Error> {
                RawValue::deserialize(deserializer)
            }

            fn visit_i64<E>(self, _: i64) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Other)
            }
            fn visit_i128<E>(self, _: i128) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Other)
            }
            fn visit_u64<E>(self, _: u64) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Other)
            }
            fn visit_u128<E>(self, _: u128) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Other)
            }
            fn visit_f64<E>(self, _: f64) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Other)
            }
            fn visit_bytes<E>(self, _: &[u8]) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Other)
            }
            fn visit_byte_buf<E>(self, _: Vec<u8>) -> std::result::Result<RawValue, E> {
                Ok(RawValue::Other)
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<RawValue, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<SemanticItem>()? {
                    items.push(item);
                }
                Ok(RawValue::Seq(items))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<RawValue, A::Error> {
                let mut seen = BTreeSet::new();
                let mut out = SemanticMap {
                    id: None,
                    name: None,
                    disabled: FieldBool::Absent,
                    group: None,
                    insert: None,
                    config: None,
                    key_count: 0,
                    strict_keys: true,
                    only_rimz_keys: true,
                    mentions_rimz: false,
                };
                while let Some(Tagged(raw_key, key_tag)) = map.next_key::<Tagged<RawValue>>()? {
                    out.key_count += 1;
                    let key = match (raw_key, key_tag) {
                        (RawValue::Str(s), None) => {
                            if !seen.insert(s.clone()) {
                                out.strict_keys = false;
                            }
                            if !matches!(s.as_str(), "id" | "name" | "disabled") {
                                out.only_rimz_keys = false;
                            }
                            Some(s)
                        }
                        _ => {
                            out.strict_keys = false;
                            out.only_rimz_keys = false;
                            None
                        }
                    };
                    let Tagged(raw_val, val_tag) = map.next_value::<Tagged<RawValue>>()?;
                    out.mentions_rimz |= raw_val.mentions_rimz();
                    let untagged = val_tag.is_none();
                    match key.as_deref() {
                        Some("id") => {
                            if let RawValue::Str(s) = &raw_val
                                && s == PLUGIN_ID
                            {
                                out.mentions_rimz = true;
                            }
                            out.id = match raw_val {
                                RawValue::Str(s) if untagged => Some(s),
                                _ => None,
                            };
                        }
                        Some("name") => {
                            out.name = match raw_val {
                                RawValue::Str(s) if untagged => Some(s),
                                _ => None,
                            };
                        }
                        Some("disabled") => {
                            out.disabled = match raw_val {
                                RawValue::Bool(flag) if untagged => FieldBool::Literal(flag),
                                _ => FieldBool::NonLiteral,
                            };
                        }
                        Some("group") => {
                            out.group = match raw_val {
                                RawValue::Bool(flag) if untagged => Some(flag),
                                _ => None,
                            };
                        }
                        Some("insert") => {
                            out.insert = match raw_val {
                                RawValue::Seq(items) if untagged => Some(items),
                                _ => None,
                            };
                        }
                        Some("config") => {
                            out.config = match raw_val {
                                RawValue::Seq(items) if untagged => Some(items),
                                _ => None,
                            };
                        }
                        _ => {}
                    }
                }
                Ok(RawValue::Map(out))
            }
        }

        deserializer.deserialize_any(RawVisitor)
    }
}

impl<'de> Deserialize<'de> for SemanticItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let Tagged(raw, tag) = Tagged::<RawValue>::deserialize(deserializer)?;
        Ok(match raw {
            RawValue::Map(map) if tag.is_none() => Self::Map(map),
            other => Self::Other {
                mentions_rimz: other.mentions_rimz(),
            },
        })
    }
}

#[derive(Default)]
struct EffectiveState {
    groups: BTreeSet<String>,
    rimz: Option<EffectiveRimz>,
}

struct EffectiveRimz {
    name: Option<String>,
    disabled_by: Option<PathBuf>,
}

impl EffectiveState {
    /// Models `@deepseek-ai/dsh-app-boot`'s `applyPatches` across composed patch layers:
    /// non-insert overrides apply only after `rimz-deepseek` has been inserted earlier in
    /// order and only when `name` is omitted/empty or matches the inserted entry's `name`.
    fn apply_layer(&mut self, items: &[SemanticItem], path: &Path) {
        for item in items {
            let Some(map) = item.as_map() else {
                continue;
            };
            if let Some(inserted) = map.insert.as_deref() {
                let target_id = map.id.as_deref();
                if target_id.is_none() || target_id.is_some_and(|gid| self.groups.contains(gid)) {
                    self.record_inserted(inserted, path);
                }
            } else if map.id.as_deref() == Some(PLUGIN_ID)
                && let Some(rimz) = &mut self.rimz
            {
                let patch_name = map.name.as_deref().filter(|name| !name.is_empty());
                if (patch_name.is_none() || patch_name == rimz.name.as_deref())
                    && let Some(flag) = map.disabled.as_literal()
                {
                    rimz.disabled_by = flag.then(|| path.to_path_buf());
                }
            }
        }
    }

    fn record_inserted(&mut self, entries: &[SemanticItem], path: &Path) {
        for entry in entries {
            let Some(map) = entry.as_map() else {
                continue;
            };
            let id = map.id.as_deref();
            if map.group == Some(true) {
                if let Some(gid) = id {
                    self.groups.insert(gid.to_owned());
                }
                if let Some(children) = map.config.as_deref() {
                    self.record_inserted(children, path);
                }
            }
            if id == Some(PLUGIN_ID) {
                let disabled = map.disabled.as_literal().unwrap_or(false);
                self.rimz = Some(EffectiveRimz {
                    name: map.name.clone(),
                    disabled_by: disabled.then(|| path.to_path_buf()),
                });
            }
        }
    }
}

enum ItemOwnership {
    RimzInsert { plugin_name: String },
    User,
    UnsafeMixed,
}

fn classify_patch_item(item: &SemanticItem, has_forbidden: bool) -> ItemOwnership {
    if has_forbidden && item.mentions_rimz() {
        return ItemOwnership::UnsafeMixed;
    }
    let Some(map) = item.as_map() else {
        return ItemOwnership::User;
    };
    let Some(entries) = map.insert.as_deref() else {
        return if !map.strict_keys && map.mentions_rimz {
            ItemOwnership::UnsafeMixed
        } else {
            ItemOwnership::User
        };
    };
    let mentions_rimz = entries
        .iter()
        .any(|entry| entry.as_map().and_then(|m| m.id.as_deref()) == Some(PLUGIN_ID));
    if !mentions_rimz {
        return if !map.strict_keys && map.mentions_rimz {
            ItemOwnership::UnsafeMixed
        } else {
            ItemOwnership::User
        };
    }
    if map.strict_keys
        && map.key_count == 1
        && entries.len() == 1
        && let Some(plugin) = entries[0].as_map()
        && plugin.strict_keys
        && plugin.only_rimz_keys
        && plugin.id.as_deref() == Some(PLUGIN_ID)
        && let Some(name) = plugin.name.as_deref()
        && !matches!(plugin.disabled, FieldBool::NonLiteral)
    {
        return ItemOwnership::RimzInsert {
            plugin_name: name.to_owned(),
        };
    }
    ItemOwnership::UnsafeMixed
}

fn has_exact_insert(items: &[SemanticItem], plugin: &Path) -> bool {
    let expected = plugin.to_string_lossy();
    let mut exact = 0usize;
    for item in items {
        match classify_patch_item(item, false) {
            ItemOwnership::RimzInsert { plugin_name } if plugin_name == expected.as_ref() => {
                exact += 1;
            }
            ItemOwnership::RimzInsert { .. } | ItemOwnership::UnsafeMixed => return false,
            ItemOwnership::User => {}
        }
    }
    exact == 1
}

fn has_any_rimz_insert(items: &[SemanticItem]) -> bool {
    items.iter().any(|item| {
        matches!(
            classify_patch_item(item, false),
            ItemOwnership::RimzInsert { .. }
        )
    })
}

struct PatchItem {
    ownership: ItemOwnership,
    range: Option<Range<usize>>,
}

enum PatchShape {
    EmptyCommentsOnly,
    EmptyFlow {
        range: Range<usize>,
        indent: usize,
        inner_lines: String,
    },
    Block {
        indent: usize,
        items: Vec<PatchItem>,
    },
}

struct PatchFile {
    shape: PatchShape,
}

impl PatchFile {
    fn parse_editable(text: &str, path: &Path) -> Result<Self> {
        if comments_and_blank_lines_only(text) {
            return Ok(Self {
                shape: PatchShape::EmptyCommentsOnly,
            });
        }
        let semantic_items = parse_semantic_items(text).ok_or_else(|| patch_refusal(path))?;

        let mut documents = 0usize;
        let mut root_style: Option<StructureStyle> = None;
        let mut root_forbidden = false;
        let mut seq_indent = 0usize;
        let mut flow_open_start = 0usize;
        let mut flow_close_end = 0usize;
        let mut styles: Vec<StructureStyle> = Vec::new();
        let mut spans: Vec<(Option<Range<usize>>, bool)> = Vec::new();
        let mut current_span: Option<(usize, usize)> = None;
        let mut current_forbidden = false;
        let mut search_floor = 0usize;

        for event_item in Parser::new_from_str(text) {
            let (event, span) = event_item.map_err(|_| patch_refusal(path))?;
            let forbidden = event_is_forbidden_yaml(&event);
            let offset = |marker| marker_byte_offset(text, marker);
            let depth = usize::from(root_style.is_some()) + styles.len();
            match event {
                Event::DocumentStart { .. } => {
                    documents += 1;
                    if documents > 1 {
                        return Err(patch_refusal(path));
                    }
                }
                Event::SequenceStart {
                    style,
                    anchor_id,
                    tag,
                    ..
                } if depth == 0 => {
                    root_style = Some(style);
                    root_forbidden = anchor_id != 0 || tag.is_some();
                    seq_indent = span.start.col();
                    if style == StructureStyle::Flow {
                        flow_open_start = offset(span.start);
                    }
                }
                Event::MappingStart { .. } | Event::Scalar { .. } | Event::Alias { .. }
                    if depth == 0 =>
                {
                    return Err(patch_refusal(path));
                }
                Event::SequenceEnd { .. } if depth == 1 => {
                    if root_style == Some(StructureStyle::Flow) {
                        flow_close_end = offset(span.end);
                    }
                }
                Event::MappingStart { style, .. } | Event::SequenceStart { style, .. } => {
                    if depth == 1 {
                        current_forbidden = forbidden;
                        if root_style == Some(StructureStyle::Block) {
                            let start =
                                find_block_item_line_start(text, search_floor, offset(span.start))
                                    .ok_or_else(|| patch_refusal(path))?;
                            current_span = Some((start, offset(span.end)));
                        }
                    } else {
                        current_forbidden |= forbidden;
                        if let Some((_, end)) = &mut current_span {
                            *end = (*end).max(offset(span.end));
                        }
                    }
                    styles.push(style);
                }
                Event::MappingEnd { .. } | Event::SequenceEnd { .. } => {
                    let style = styles.pop().ok_or_else(|| patch_refusal(path))?;
                    if style == StructureStyle::Flow
                        && let Some((_, end)) = &mut current_span
                    {
                        *end = (*end).max(offset(span.end));
                    }
                    if styles.is_empty() {
                        let range = if root_style == Some(StructureStyle::Block) {
                            let (start, end) =
                                current_span.take().ok_or_else(|| patch_refusal(path))?;
                            let r = extend_span_to_line_end(text, start, end);
                            search_floor = r.end;
                            Some(r)
                        } else {
                            None
                        };
                        spans.push((range, current_forbidden));
                        current_forbidden = false;
                    }
                }
                Event::Scalar { .. } | Event::Alias { .. } => {
                    if !styles.is_empty() {
                        current_forbidden |= forbidden;
                        if let Some((_, end)) = &mut current_span {
                            *end = (*end).max(offset(span.end));
                        }
                    } else {
                        let range = if root_style == Some(StructureStyle::Block) {
                            let start =
                                find_block_item_line_start(text, search_floor, offset(span.start))
                                    .ok_or_else(|| patch_refusal(path))?;
                            let r = extend_span_to_line_end(text, start, offset(span.end));
                            search_floor = r.end;
                            Some(r)
                        } else {
                            None
                        };
                        spans.push((range, forbidden));
                    }
                }
                _ => {}
            }
        }

        if root_forbidden || !styles.is_empty() || spans.len() != semantic_items.len() {
            return Err(patch_refusal(path));
        }
        let shape = match root_style.ok_or_else(|| patch_refusal(path))? {
            StructureStyle::Flow if spans.is_empty() => {
                let (range, inner_lines) =
                    parse_empty_flow_span(text, flow_open_start, flow_close_end)
                        .ok_or_else(|| patch_refusal(path))?;
                PatchShape::EmptyFlow {
                    range,
                    indent: seq_indent,
                    inner_lines,
                }
            }
            StructureStyle::Block => {
                let items = semantic_items
                    .iter()
                    .zip(spans)
                    .map(|(item, (range, has_forbidden))| PatchItem {
                        ownership: classify_patch_item(item, has_forbidden),
                        range,
                    })
                    .collect();
                PatchShape::Block {
                    indent: seq_indent,
                    items,
                }
            }
            _ => return Err(patch_refusal(path)),
        };
        Ok(Self { shape })
    }

    fn render_install(&self, original: &str, plugin: &Path, path: &Path) -> Result<String> {
        let expected_name = plugin.to_string_lossy();
        let eol = detect_line_ending(original);
        let had_trailing_newline = original.is_empty() || original.ends_with('\n');
        let candidate = match &self.shape {
            PatchShape::EmptyCommentsOnly => {
                let block = format_insert_block(0, &expected_name, eol)?;
                if original.is_empty() || original.ends_with('\n') {
                    format!("{original}{block}")
                } else {
                    format!("{original}{eol}{block}")
                }
            }
            PatchShape::EmptyFlow {
                range,
                indent,
                inner_lines,
            } => {
                let block = format_insert_block(*indent, &expected_name, eol)?;
                format!(
                    "{}{inner_lines}{block}{}",
                    &original[..range.start],
                    &original[range.end..]
                )
            }
            PatchShape::Block { indent, items } => {
                if items
                    .iter()
                    .any(|item| matches!(item.ownership, ItemOwnership::UnsafeMixed))
                {
                    return Err(patch_refusal(path));
                }
                let rimz_indices: Vec<usize> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, item)| {
                        matches!(item.ownership, ItemOwnership::RimzInsert { .. }).then_some(idx)
                    })
                    .collect();
                if rimz_indices.len() == 1
                    && let ItemOwnership::RimzInsert { plugin_name } =
                        &items[rimz_indices[0]].ownership
                    && plugin_name == expected_name.as_ref()
                {
                    return Ok(original.to_owned());
                }
                let block = format_insert_block(*indent, &expected_name, eol)?;
                if rimz_indices.is_empty() {
                    let insert_pos = items
                        .last()
                        .and_then(|item| item.range.as_ref())
                        .map_or(original.len(), |range| range.end);
                    let prefix = if insert_pos > 0
                        && original.as_bytes().get(insert_pos - 1) != Some(&b'\n')
                    {
                        eol
                    } else {
                        ""
                    };
                    format!(
                        "{}{prefix}{block}{}",
                        &original[..insert_pos],
                        &original[insert_pos..]
                    )
                } else {
                    let mut out = original.to_owned();
                    for &idx in rimz_indices.iter().rev() {
                        let range = items[idx]
                            .range
                            .clone()
                            .ok_or_else(|| patch_refusal(path))?;
                        let replacement = if idx == rimz_indices[0] {
                            block.as_str()
                        } else {
                            ""
                        };
                        out.replace_range(range, replacement);
                    }
                    out
                }
            }
        };
        let candidate = finish_trailing_newline(candidate, had_trailing_newline, eol);
        Self::parse_editable(&candidate, path)?;
        Ok(candidate)
    }

    fn render_uninstall(&self, original: &str, path: &Path) -> Result<(String, bool)> {
        let PatchShape::Block { indent, items } = &self.shape else {
            return Ok((original.to_owned(), false));
        };
        if items
            .iter()
            .any(|item| matches!(item.ownership, ItemOwnership::UnsafeMixed))
        {
            return Err(patch_refusal(path));
        }
        let rimz_indices: Vec<usize> = items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                matches!(item.ownership, ItemOwnership::RimzInsert { .. }).then_some(idx)
            })
            .collect();
        if rimz_indices.is_empty() {
            return Ok((original.to_owned(), false));
        }
        let eol = detect_line_ending(original);
        let had_trailing_newline = original.is_empty() || original.ends_with('\n');
        let leaves_empty = rimz_indices.len() == items.len();
        let empty_replacement = format!("{}[]{eol}", " ".repeat(*indent));
        let mut out = original.to_owned();
        for &idx in rimz_indices.iter().rev() {
            let range = items[idx]
                .range
                .clone()
                .ok_or_else(|| patch_refusal(path))?;
            let replacement = if leaves_empty && idx == rimz_indices[0] {
                empty_replacement.as_str()
            } else {
                ""
            };
            out.replace_range(range, replacement);
        }
        let out = finish_trailing_newline(out, had_trailing_newline, eol);
        Self::parse_editable(&out, path)?;
        Ok((out, true))
    }
}

fn parse_empty_flow_span(
    text: &str,
    open_start: usize,
    close_end: usize,
) -> Option<(Range<usize>, String)> {
    if open_start >= close_end
        || close_end > text.len()
        || text.as_bytes().get(open_start) != Some(&b'[')
    {
        return None;
    }
    let close_bracket = open_start + 1 + text[open_start + 1..close_end].rfind(']')?;
    let line_start = text[..open_start].rfind('\n').map_or(0, |idx| idx + 1);
    let line_end = extend_span_to_line_end(text, line_start, close_bracket + 1).end;
    let before = &text[line_start..open_start];
    let after = &text[close_bracket + 1..line_end];
    if !before.bytes().all(|b| matches!(b, b' ' | b'\t'))
        || !after
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        return None;
    }
    let inside = &text[open_start + 1..close_bracket];
    let inner_lines = if let Some(first_nl) = inside.find('\n') {
        let last_nl = inside.rfind('\n')?;
        let after_open = &inside[..first_nl];
        let before_close = &inside[last_nl + 1..];
        if !after_open
            .bytes()
            .all(|b| matches!(b, b' ' | b'\t' | b'\r'))
            || !before_close.bytes().all(|b| matches!(b, b' ' | b'\t'))
        {
            return None;
        }
        inside[first_nl + 1..=last_nl].to_owned()
    } else {
        if !inside.bytes().all(|b| matches!(b, b' ' | b'\t')) {
            return None;
        }
        String::new()
    };
    Some((line_start..line_end, inner_lines))
}

fn detect_line_ending(text: &str) -> &'static str {
    match text.find('\n') {
        Some(idx) if idx > 0 && text.as_bytes()[idx - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

fn finish_trailing_newline(mut text: String, had_trailing_newline: bool, eol: &str) -> String {
    if !had_trailing_newline {
        if let Some(stripped) = text.strip_suffix(eol) {
            text.truncate(stripped.len());
        } else if text.ends_with('\n') {
            text.pop();
            if text.ends_with('\r') {
                text.pop();
            }
        }
    }
    text
}

fn format_insert_block(indent: usize, plugin_name: &str, eol: &str) -> Result<String> {
    let quoted = serde_json::to_string(plugin_name).map_err(|_| AgentErr::Install {
        agent: "deepseek",
        reason: "could not serialize DeepSeek plugin path for cordis.patch.yml".into(),
    })?;
    let pad = " ".repeat(indent);
    Ok(format!(
        "{pad}- insert:{eol}{pad}    - id: {PLUGIN_ID}{eol}{pad}      name: {quoted}{eol}"
    ))
}

fn find_block_item_line_start(text: &str, floor: usize, item_start: usize) -> Option<usize> {
    if item_start < floor || item_start > text.len() {
        return None;
    }
    // Scan forward from the prior top-level item's end so node properties
    // (`&anchor`, `!!tag`) or comments between `-` and the item value stay
    // inside the item's span, while document markers (`---`) are skipped.
    let mut cursor = floor;
    while cursor < item_start {
        let line_end = text[cursor..item_start]
            .find('\n')
            .map_or(item_start, |rel| cursor + rel + 1);
        let line = &text[cursor..line_end];
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(rest) = trimmed.strip_prefix('-')
            && rest
                .as_bytes()
                .first()
                .is_none_or(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            return Some(cursor);
        }
        cursor = line_end;
    }
    None
}

#[cfg(test)]
mod tests;
