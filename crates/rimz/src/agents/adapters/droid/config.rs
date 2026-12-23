//! Read-only projection of Factory custom-model settings.
//!
//! Only display/pricing identity and context capacity cross this boundary.
//! Credentials, endpoints, provider options, and environment interpolation are
//! intentionally absent from the typed projection and from every error path:
//! the load filter reads their presence, and the placeholder-key check reads
//! the key only to compare it.
//!
//! The catalogue mirrors Droid 0.218.2: each settings file loads and names its
//! own entries, `settings.local.json` replaces its sibling's list, the folder's
//! legacy `config.json` appends entries it does not already hold, and the
//! project folder precedes the user folder with duplicate ids dropped.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::agents::transcript_fs::deserialize_optional_u64_lossy;

/// Template keys Droid ships in sample configs; entries carrying one are dropped.
const PLACEHOLDER_API_KEYS: [&str; 2] = ["YOUR_API_KEY", "YOUR_OPENAI_API_KEY"];

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ResolvedModel {
    pub model_id: Option<String>,
    pub display_name: Option<String>,
    pub max_context_limit: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SettingsProjection {
    #[serde(rename = "customModels")]
    custom_models: Option<Vec<Value>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LegacyProjection {
    custom_models: Option<Vec<Value>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CustomModel {
    #[serde(deserialize_with = "string_only")]
    id: Option<String>,
    #[serde(rename = "displayName", deserialize_with = "string_only")]
    display_name: Option<String>,
    #[serde(deserialize_with = "string_only")]
    model: Option<String>,
    #[serde(deserialize_with = "string_only")]
    provider: Option<String>,
    #[serde(rename = "baseUrl", deserialize_with = "is_string")]
    has_base_url: bool,
    #[serde(rename = "bedrock", deserialize_with = "is_object")]
    has_bedrock: bool,
    #[serde(rename = "apiKey", deserialize_with = "is_placeholder_key")]
    placeholder_key: bool,
    #[serde(deserialize_with = "deserialize_optional_u64_lossy")]
    index: Option<u64>,
    #[serde(
        rename = "maxContextLimit",
        deserialize_with = "deserialize_optional_u64_lossy"
    )]
    max_context_limit: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LegacyCustomModel {
    #[serde(deserialize_with = "string_only")]
    model_display_name: Option<String>,
    #[serde(deserialize_with = "string_only")]
    model: Option<String>,
    #[serde(deserialize_with = "string_only")]
    provider: Option<String>,
    #[serde(rename = "base_url", deserialize_with = "is_string")]
    has_base_url: bool,
    #[serde(rename = "bedrock", deserialize_with = "is_object")]
    has_bedrock: bool,
    #[serde(rename = "api_key", deserialize_with = "is_placeholder_key")]
    placeholder_key: bool,
    #[serde(deserialize_with = "deserialize_optional_u64_lossy")]
    max_context_limit: Option<u64>,
}

/// One entry that survived Droid's load filter, before its id is assigned.
struct LoadedModel {
    stored_id: Option<String>,
    name: String,
    model: String,
    index: Option<u64>,
    max_context_limit: Option<u64>,
    /// Droid throws on a provider outside its four wire protocols, which
    /// rejects the whole list the entry came from.
    provider_supported: bool,
}

struct CatalogEntry {
    id: String,
    index: u64,
    name: String,
    model: String,
    max_context_limit: Option<u64>,
}

trait Loadable {
    fn load(self) -> Option<LoadedModel>;
}

impl Loadable for CustomModel {
    fn load(self) -> Option<LoadedModel> {
        let model = self.model?;
        let provider = self.provider?;
        if !(self.has_base_url || self.has_bedrock) || self.placeholder_key {
            return None;
        }
        Some(LoadedModel {
            stored_id: self.id,
            name: self.display_name.unwrap_or_else(|| model.clone()),
            model,
            index: self.index,
            max_context_limit: self.max_context_limit,
            provider_supported: supported_provider(&provider),
        })
    }
}

impl Loadable for LegacyCustomModel {
    fn load(self) -> Option<LoadedModel> {
        let model = self.model?;
        let provider = self.provider?;
        if !(self.has_base_url || self.has_bedrock) || self.placeholder_key {
            return None;
        }
        Some(LoadedModel {
            stored_id: None,
            name: self
                .model_display_name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| model.clone()),
            model,
            index: None,
            max_context_limit: self.max_context_limit,
            provider_supported: supported_provider(&provider),
        })
    }
}

pub(super) fn resolve_model(
    raw: Option<&str>,
    session_cwd: Option<&Path>,
    login_env: &BTreeMap<String, String>,
) -> ResolvedModel {
    let Some(raw) = raw.and_then(non_empty) else {
        return ResolvedModel::default();
    };
    if !raw.starts_with("custom:") {
        return ResolvedModel {
            model_id: Some(raw.to_owned()),
            ..ResolvedModel::default()
        };
    }
    if let Some(cwd) = session_cwd
        && let Ok(user_settings) = super::droid_settings_path(login_env)
        && let Some(resolved) = resolve_custom_model_from_cwd(raw, cwd, &user_settings)
    {
        return resolved;
    }
    ResolvedModel {
        display_name: crate::agents::model_display::strip_factory_custom_selector(raw)
            .map(str::to_owned),
        ..ResolvedModel::default()
    }
}

fn resolve_custom_model_from_cwd(
    selector: &str,
    cwd: &Path,
    user_settings: &Path,
) -> Option<ResolvedModel> {
    let raw_model = selector.strip_prefix("custom:")?;
    if !cwd.is_absolute() {
        return None;
    }
    let mut catalog = folder_catalog(&cwd.join(".factory/settings.json"))?;
    for entry in folder_catalog(user_settings)? {
        if !catalog.iter().any(|held| held.id == entry.id) {
            catalog.push(entry);
        }
    }

    if let Some(entry) = catalog.iter().find(|entry| entry.id == selector) {
        return resolved(entry);
    }
    if let Some(name) = generated_selector_name(raw_model) {
        let by_index = catalog.iter().find(|entry| {
            let prefix = format!("custom:{}-", slug(&entry.name));
            entry.id.starts_with(&prefix) && format!("{prefix}{}", entry.index) == selector
        });
        if let Some(entry) = by_index {
            return resolved(entry);
        }
        let by_name = catalog
            .iter()
            .filter(|entry| slug(&entry.name) == name)
            .collect::<Vec<_>>();
        if let [entry] = by_name.as_slice()
            && entry.id.starts_with(&format!("custom:{name}-"))
        {
            return resolved(entry);
        }
    }
    catalog
        .iter()
        .find(|entry| entry.model == raw_model)
        .and_then(resolved)
}

/// One settings folder's effective catalogue, named by its `settings.json`.
fn folder_catalog(settings: &Path) -> Option<Vec<CatalogEntry>> {
    let base = current_list(read_optional(settings)?)?;
    let local = current_list(read_optional(
        &settings.with_file_name("settings.local.json"),
    )?)?;
    let mut catalog = assign_ids(local.or(base).unwrap_or_default());

    // Droid skips an unreadable or rejected legacy file rather than failing
    // the folder.
    let legacy = read_optional::<LegacyProjection>(&settings.with_file_name("config.json"))
        .flatten()
        .and_then(|projection| projection.custom_models)
        .and_then(load_list::<LegacyCustomModel>)
        .unwrap_or_default();
    let legacy = assign_ids(legacy);
    for entry in legacy {
        if !catalog
            .iter()
            .any(|held| held.model == entry.model || held.id == entry.id)
        {
            catalog.push(entry);
        }
    }
    Some(catalog)
}

/// A settings file's `customModels`, absent as `Some(None)`; `None` when Droid
/// would reject the file.
fn current_list(projection: Option<SettingsProjection>) -> Option<Option<Vec<LoadedModel>>> {
    match projection.and_then(|projection| projection.custom_models) {
        None => Some(None),
        Some(entries) => load_list::<CustomModel>(entries).map(Some),
    }
}

/// One file's entries after Droid's load filter, or `None` when an entry names
/// a provider Droid rejects.
fn load_list<T: serde::de::DeserializeOwned + Loadable>(
    entries: Vec<Value>,
) -> Option<Vec<LoadedModel>> {
    let loaded = entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<T>(entry).ok())
        .filter_map(Loadable::load)
        .collect::<Vec<_>>();
    loaded
        .iter()
        .all(|model| model.provider_supported)
        .then_some(loaded)
}

fn supported_provider(provider: &str) -> bool {
    matches!(
        provider.to_lowercase().replace('_', "-").as_str(),
        "anthropic" | "openai" | "generic-chat-completion-api" | "bedrock-converse"
    )
}

/// Droid's generated id: `custom:<slug>-<n>`, where `n` counts earlier entries
/// of the same file sharing the slug. A stored id wins.
fn assign_ids(loaded: Vec<LoadedModel>) -> Vec<CatalogEntry> {
    let mut ordinals = HashMap::<String, u64>::new();
    loaded
        .into_iter()
        .enumerate()
        .map(|(position, model)| {
            let slug = slug(&model.name);
            let ordinal = ordinals.entry(slug.clone()).or_default();
            let generated = format!("custom:{slug}-{ordinal}");
            *ordinal += 1;
            CatalogEntry {
                id: model.stored_id.unwrap_or(generated),
                index: model.index.unwrap_or(position as u64),
                name: model.name,
                model: model.model,
                max_context_limit: model.max_context_limit,
            }
        })
        .collect()
}

fn slug(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join("-")
}

/// The name part of a `<name>-<n>` selector body, when `n` is a canonical
/// non-negative integer.
fn generated_selector_name(body: &str) -> Option<&str> {
    let (name, ordinal) = body.rsplit_once('-')?;
    let canonical = ordinal
        .parse::<u64>()
        .is_ok_and(|value| value.to_string() == ordinal);
    (!name.is_empty() && canonical).then_some(name)
}

fn read_optional<T: serde::de::DeserializeOwned>(path: &Path) -> Option<Option<T>> {
    if !path.exists() {
        return Some(None);
    }
    let bytes = std::fs::read(path).ok()?;
    crate::agents::jsonc::from_slice(&bytes).ok().map(Some)
}

fn resolved(entry: &CatalogEntry) -> Option<ResolvedModel> {
    let model_id = non_empty(&entry.model)?;
    Some(ResolvedModel {
        display_name: Some(non_empty(&entry.name).unwrap_or(model_id).to_owned()),
        model_id: Some(model_id.to_owned()),
        max_context_limit: entry.max_context_limit.filter(|limit| *limit > 0),
    })
}

fn non_empty(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

fn string_only<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Ok(match Option::<Value>::deserialize(deserializer)? {
        Some(Value::String(value)) => Some(value),
        _ => None,
    })
}

fn is_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(matches!(
        Option::<Value>::deserialize(deserializer)?,
        Some(Value::String(_))
    ))
}

fn is_object<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(matches!(
        Option::<Value>::deserialize(deserializer)?,
        Some(Value::Object(_))
    ))
}

fn is_placeholder_key<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(matches!(
        Option::<Value>::deserialize(deserializer)?,
        Some(Value::String(key)) if PLACEHOLDER_API_KEYS.contains(&key.as_str())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Resolved {
        model_id: String,
        display_name: String,
        max_context_limit: Option<u64>,
    }

    fn resolve_in(selector: &str, cwd: &Path, user_settings: &Path) -> ResolvedModel {
        let env = BTreeMap::from([(
            "RIMZ_DROID_SETTINGS".to_owned(),
            user_settings.to_string_lossy().into_owned(),
        )]);
        resolve_model(Some(selector), Some(cwd), &env)
    }

    fn resolve_custom_model(selector: &str, cwd: &Path, user_settings: &Path) -> Option<Resolved> {
        let resolved = resolve_in(selector, cwd, user_settings);
        Some(Resolved {
            model_id: resolved.model_id?,
            display_name: resolved.display_name?,
            max_context_limit: resolved.max_context_limit,
        })
    }

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn exact_id_uses_highest_precedence_and_exposes_no_secret_fields() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let user = root.path().join("user/settings.json");
        write(
            &user,
            r#"{"customModels":[{"id":"custom:deepseek","displayName":"User DeepSeek","model":"old-model","provider":"openai","baseUrl":"https://user.invalid","apiKey":"secret-user"}]}"#,
        );
        write(
            &cwd.join(".factory/settings.local.json"),
            r#"{// comment
              "customModels":[{"id":"custom:deepseek","displayName":"DeepSeek V4 Pro","model":"deepseek-v4-pro","provider":"openai","maxContextLimit":200000,"baseUrl":"https://secret.invalid","apiKey":"${SECRET}"}],
            }"#,
        );

        let resolved = resolve_custom_model("custom:deepseek", &cwd, &user).unwrap();
        assert_eq!(resolved.display_name, "DeepSeek V4 Pro");
        assert_eq!(resolved.model_id, "deepseek-v4-pro");
        assert_eq!(resolved.max_context_limit, Some(200_000));
        let debug = format!("{:?}", resolve_in("custom:deepseek", &cwd, &user));
        assert!(!debug.contains("secret"));
        assert!(!debug.contains("baseUrl"));
    }

    #[test]
    fn generated_ids_count_per_name_and_skip_filtered_entries() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let user = root.path().join("user/settings.json");
        write(
            &user,
            r#"{"customModels":[
              {"displayName":"Other","model":"other","provider":"openai","baseUrl":"https://o.invalid"},
              {"displayName":"Draft","model":"draft","provider":"openai","baseUrl":"https://d.invalid","apiKey":"YOUR_API_KEY"},
              {"displayName":"No Endpoint","model":"none","provider":"openai"},
              {"id":"custom:pinned","displayName":"DeepSeek  V4","model":"pinned","provider":"openai","baseUrl":"https://p.invalid"},
              {"displayName":" DeepSeek V4 ","model":"deepseek-v4-pro","provider":"anthropic","bedrock":{},"maxContextLimit":128000},
              {"model":"bare-model","provider":"openai","baseUrl":"https://b.invalid"}
            ]}"#,
        );

        let resolved = resolve_custom_model("custom:DeepSeek-V4-1", &cwd, &user).unwrap();
        assert_eq!(resolved.model_id, "deepseek-v4-pro");
        assert_eq!(resolved.display_name, "DeepSeek V4");
        assert_eq!(resolved.max_context_limit, Some(128_000));
        assert_eq!(
            resolve_custom_model("custom:bare-model-0", &cwd, &user)
                .unwrap()
                .display_name,
            "bare-model"
        );
        assert_eq!(
            resolve_custom_model("custom:pinned", &cwd, &user)
                .unwrap()
                .model_id,
            "pinned"
        );
        assert!(resolve_custom_model("custom:Draft-0", &cwd, &user).is_none());
        assert!(resolve_custom_model("custom:No-Endpoint-0", &cwd, &user).is_none());
        assert_eq!(
            resolve_custom_model("custom:other", &cwd, &user)
                .unwrap()
                .display_name,
            "Other",
            "a bare custom model selector falls back to the model field"
        );
    }

    #[test]
    fn stale_selectors_fall_back_by_index_then_unique_name() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let user = root.path().join("user/settings.json");
        write(
            &user,
            r#"{"customModels":[
              {"displayName":"Other","model":"other","provider":"openai","baseUrl":"https://o.invalid"},
              {"displayName":"Solo","model":"solo","provider":"openai","baseUrl":"https://s.invalid"}
            ]}"#,
        );
        assert_eq!(
            resolve_custom_model("custom:Solo-1", &cwd, &user)
                .unwrap()
                .model_id,
            "solo",
            "a pre-ordinal selector carries the entry's position"
        );
        assert_eq!(
            resolve_custom_model("custom:Solo-7", &cwd, &user)
                .unwrap()
                .model_id,
            "solo"
        );
        assert!(resolve_custom_model("custom:Missing-0", &cwd, &user).is_none());
    }

    #[test]
    fn folders_merge_by_id_and_malformed_settings_abstain() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let user = root.path().join("user/settings.json");
        write(
            &user,
            r#"{"customModels":[{"displayName":"Same","model":"user","provider":"openai","baseUrl":"https://u.invalid"},{"displayName":"User Only","model":"user-only","provider":"openai","baseUrl":"https://u.invalid"}]}"#,
        );
        write(
            &cwd.join(".factory/settings.json"),
            r#"{"customModels":[{"displayName":"Same","model":"project","provider":"openai","baseUrl":"https://p.invalid"}]}"#,
        );
        assert_eq!(
            resolve_custom_model("custom:Same-0", &cwd, &user)
                .unwrap()
                .model_id,
            "project"
        );
        assert_eq!(
            resolve_custom_model("custom:User-Only-0", &cwd, &user)
                .unwrap()
                .model_id,
            "user-only"
        );

        write(
            &cwd.join(".factory/settings.local.json"),
            r#"{"customModels":[{"displayName":"Local","model":"local","provider":"openai","baseUrl":"https://l.invalid"}]}"#,
        );
        assert_eq!(
            resolve_custom_model("custom:Same-0", &cwd, &user)
                .unwrap()
                .model_id,
            "user",
            "settings.local.json replaces its sibling's list"
        );

        write(
            &cwd.join(".factory/settings.json"),
            r#"{"customModels":[{"displayName":"Typo","model":"typo","provider":"open-ai","baseUrl":"https://t.invalid"}]}"#,
        );
        assert!(
            resolve_custom_model("custom:Same-0", &cwd, &user).is_none(),
            "Droid rejects a settings file naming an unsupported provider"
        );

        write(&cwd.join(".factory/settings.local.json"), "{ malformed");
        assert!(resolve_custom_model("custom:Same-0", &cwd, &user).is_none());
    }

    #[test]
    fn legacy_config_appends_entries_the_current_catalogue_lacks() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let user = root.path().join("user/settings.json");
        write(
            &user.with_file_name("config.json"),
            r#"{"custom_models":[
              {"model_display_name":"Legacy Model","model":"legacy-model","provider":"openai","base_url":"https://l.invalid","max_context_limit":64000},
              {"model_display_name":"Shadowed","model":"current","provider":"openai","base_url":"https://l.invalid"}
            ]}"#,
        );
        let resolved = resolve_custom_model("custom:Legacy-Model-0", &cwd, &user).unwrap();
        assert_eq!(resolved.model_id, "legacy-model");
        assert_eq!(resolved.max_context_limit, Some(64_000));

        write(
            &user,
            r#"{"customModels":[{"displayName":"Current","model":"current","provider":"openai","baseUrl":"https://c.invalid"}]}"#,
        );
        assert_eq!(
            resolve_custom_model("custom:Legacy-Model-0", &cwd, &user)
                .unwrap()
                .model_id,
            "legacy-model"
        );
        assert!(
            resolve_custom_model("custom:Shadowed-0", &cwd, &user).is_none(),
            "a legacy entry whose model the current catalogue holds is dropped"
        );

        write(
            &user.with_file_name("config.json"),
            r#"{"custom_models":[
              {"model_display_name":"Legacy Model","model":"legacy-model","provider":"Bedrock_Converse","bedrock":{}},
              {"model_display_name":"Typo","model":"typo","provider":"gemini","base_url":"https://l.invalid"}
            ]}"#,
        );
        assert!(resolve_custom_model("custom:Legacy-Model-0", &cwd, &user).is_none());
        assert_eq!(
            resolve_custom_model("custom:Current-0", &cwd, &user)
                .unwrap()
                .model_id,
            "current",
            "a rejected legacy file is skipped without failing the folder"
        );
    }

    #[test]
    fn openai_placeholder_api_key_entry_is_skipped() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let user = root.path().join("user/settings.json");
        write(
            &user,
            r#"{"customModels":[{"displayName":"Draft","model":"draft","provider":"openai","baseUrl":"https://d.invalid","apiKey":"YOUR_OPENAI_API_KEY"}]}"#,
        );
        assert!(resolve_custom_model("custom:Draft-0", &cwd, &user).is_none());
    }

    #[test]
    fn invalid_json_legacy_config_is_skipped_and_current_catalogue_resolves() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let user = root.path().join("user/settings.json");
        write(
            &user,
            r#"{"customModels":[{"displayName":"Current","model":"current","provider":"openai","baseUrl":"https://c.invalid"}]}"#,
        );
        write(&user.with_file_name("config.json"), "{ malformed");

        let resolved = resolve_custom_model("custom:Current-0", &cwd, &user).unwrap();
        assert_eq!(resolved.model_id, "current");
    }

    #[test]
    fn empty_legacy_display_name_falls_back_to_model() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let user = root.path().join("user/settings.json");
        write(
            &user.with_file_name("config.json"),
            r#"{"custom_models":[{"model_display_name":"","model":"legacy-model","provider":"openai","base_url":"https://l.invalid"}]}"#,
        );

        let resolved = resolve_custom_model("custom:legacy-model-0", &cwd, &user).unwrap();
        assert_eq!(resolved.model_id, "legacy-model");
        assert_eq!(resolved.display_name, "legacy-model");
    }

    #[test]
    fn resolve_model_handles_plain_blank_and_unresolved_custom_selectors() {
        let empty = BTreeMap::new();
        assert_eq!(resolve_model(None, None, &empty), ResolvedModel::default());
        assert_eq!(
            resolve_model(Some("   "), None, &empty),
            ResolvedModel::default()
        );
        assert_eq!(
            resolve_model(Some(" gpt-5 "), None, &empty),
            ResolvedModel {
                model_id: Some("gpt-5".to_owned()),
                display_name: None,
                max_context_limit: None,
            }
        );
        assert_eq!(
            resolve_model(Some("custom:DeepSeek-V4-0"), None, &empty),
            ResolvedModel {
                model_id: None,
                display_name: Some("DeepSeek-V4".to_owned()),
                max_context_limit: None,
            }
        );
    }
}
