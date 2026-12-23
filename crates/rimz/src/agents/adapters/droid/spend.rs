use std::collections::BTreeMap;
use std::path::Path;

use crate::agents::pricing::{PriceBook, TokenSplit};
use crate::agents::spending::{CachedEntry, SpendCursor, SpendParse, SpendUpdate};
use crate::agents::{AgentCost, AgentSessionUsage};

use super::{config, transcript};

pub(super) fn parse(path: &Path, prices: &PriceBook) -> SpendParse {
    let snapshot = match transcript::settings_snapshot(path) {
        Ok(Some(snapshot)) => snapshot,
        read => {
            return SpendParse {
                read_error: read.err().map(|error| error.kind()),
                ..SpendParse::default()
            };
        }
    };
    let Some(canonical) = config::resolve_model(
        snapshot.telemetry.model.as_deref(),
        snapshot.session_cwd.as_deref(),
        &crate::agents::ambient_env(),
    )
    .model_id
    else {
        return SpendParse::default();
    };
    let Some(usage) = snapshot.telemetry.session_usage else {
        return SpendParse::default();
    };
    let Some((split, cost_usd)) = price_exact_model(&canonical, &usage, prices) else {
        return SpendParse::default();
    };
    let Some(session_id) = session_id(&snapshot.settings_path) else {
        return SpendParse::default();
    };
    let ts_secs = snapshot.stat.mtime_secs.max(0) as u64;
    let entry = CachedEntry {
        dedup_key: Some(format!("droid-settings:{session_id}").into_boxed_str()),
        thread_id: Some(session_id.into_boxed_str()),
        model: Some(canonical.as_str().into()),
        ..CachedEntry::new(ts_secs, cost_usd, &split)
    };
    SpendParse {
        entries: vec![entry],
        origin: snapshot.session_cwd,
        cursor: SpendCursor::default(),
        unknown_models: BTreeMap::new(),
        update: SpendUpdate::Replace,
        read_error: None,
    }
}

fn price_exact_model(
    model: &str,
    usage: &AgentSessionUsage,
    prices: &PriceBook,
) -> Option<(TokenSplit, f64)> {
    let price = prices.exact_price(model)?;
    let split = TokenSplit::new(
        usage.input_tokens.unwrap_or(0),
        usage
            .output_tokens
            .unwrap_or(0)
            .saturating_add(usage.thinking_tokens.unwrap_or(0)),
    )
    .cached(
        usage.cache_creation_input_tokens.unwrap_or(0),
        usage.cache_read_input_tokens.unwrap_or(0),
    );
    if split == TokenSplit::default() {
        return None;
    }
    Some((
        split,
        price.session_cost(
            split.input,
            split.output,
            split.cache_write,
            split.cache_read,
        ),
    ))
}

pub(super) fn live_cost(
    model: Option<&str>,
    usage: Option<&AgentSessionUsage>,
    prices: &PriceBook,
) -> Option<AgentCost> {
    let (_, cost_usd) = price_exact_model(model?, usage?, prices)?;
    Some(AgentCost {
        total_cost_usd: Some(cost_usd),
        ..AgentCost::default()
    })
}

fn session_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let id = name.strip_suffix(".settings.json")?.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_price_counts_thinking_as_output_and_cache_creation_as_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sess-1.settings.json");
        std::fs::write(
            &path,
            r#"{
              "model":"priced-model",
              "tokenUsage":{
                "inputTokens":100,
                "outputTokens":20,
                "cacheCreationTokens":30,
                "cacheReadTokens":40,
                "thinkingTokens":5
              }
            }"#,
        )
        .unwrap();
        let prices = PriceBook::from_litellm_json(
            r#"{"priced-model":{"input_cost_per_token":0.001,"output_cost_per_token":0.002,"cache_creation_input_token_cost":0.003,"cache_read_input_token_cost":0.0001}}"#,
        );

        let parsed = parse(&path, &prices);
        assert_eq!(parsed.update, SpendUpdate::Replace);
        let entry = &parsed.entries[0];
        assert_eq!(
            (
                entry.input,
                entry.output,
                entry.cache_write,
                entry.cache_read
            ),
            (100, 25, 30, 40)
        );
        assert!((entry.cost_usd - 0.244).abs() < 1e-12);
        assert_eq!(entry.thread_id.as_deref(), Some("sess-1"));
    }

    #[test]
    fn cumulative_session_totals_price_at_base_rates_above_long_context_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sess-long.settings.json");
        std::fs::write(
            &path,
            r#"{
              "model":"tiered-model",
              "tokenUsage":{
                "inputTokens":300000,
                "outputTokens":10000,
                "cacheCreationTokens":20000,
                "cacheReadTokens":50000,
                "thinkingTokens":5000
              }
            }"#,
        )
        .unwrap();
        let prices = PriceBook::from_litellm_json(
            r#"{
              "tiered-model":{
                "input_cost_per_token":0.000001,
                "input_cost_per_token_above_200k_tokens":0.000002,
                "output_cost_per_token":0.00001,
                "output_cost_per_token_above_200k_tokens":0.00002,
                "cache_creation_input_token_cost":0.00000125,
                "cache_creation_input_token_cost_above_200k_tokens":0.0000025,
                "cache_read_input_token_cost":0.0000001,
                "cache_read_input_token_cost_above_200k_tokens":0.0000002
              }
            }"#,
        );

        let expected = 300_000.0 * 1e-6 + 15_000.0 * 1e-5 + 20_000.0 * 1.25e-6 + 50_000.0 * 1e-7;
        let parsed = parse(&path, &prices);
        assert!((parsed.entries[0].cost_usd - expected).abs() < 1e-12);

        let usage = AgentSessionUsage {
            input_tokens: Some(300_000),
            output_tokens: Some(10_000),
            cache_creation_input_tokens: Some(20_000),
            cache_read_input_tokens: Some(50_000),
            thinking_tokens: Some(5_000),
        };
        let live = live_cost(Some("tiered-model"), Some(&usage), &prices)
            .unwrap()
            .total_cost_usd
            .unwrap();
        assert!((live - expected).abs() < 1e-12);
    }

    #[test]
    fn fuzzy_or_unknown_models_produce_no_cost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sess.settings.json");
        std::fs::write(
            &path,
            r#"{"model":"priced-model-vendor-suffix","tokenUsage":{"inputTokens":100}}"#,
        )
        .unwrap();
        let prices = PriceBook::from_litellm_json(
            r#"{"priced-model":{"input_cost_per_token":0.001,"output_cost_per_token":0.002}}"#,
        );

        assert!(parse(&path, &prices).entries.is_empty());
    }

    #[test]
    fn pure_live_pricing_needs_no_backing_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "temporary").unwrap();
        let usage = AgentSessionUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            cache_creation_input_tokens: Some(30),
            cache_read_input_tokens: Some(40),
            thinking_tokens: Some(5),
        };
        let prices = PriceBook::from_litellm_json(
            r#"{"priced-model":{"input_cost_per_token":0.001,"output_cost_per_token":0.002,"cache_creation_input_token_cost":0.003,"cache_read_input_token_cost":0.0001}}"#,
        );
        std::fs::remove_file(path).unwrap();
        let cost = live_cost(Some("priced-model"), Some(&usage), &prices)
            .unwrap()
            .total_cost_usd
            .unwrap();
        assert!((cost - 0.244).abs() < 1e-12);
    }

    #[test]
    fn custom_model_spend_requires_validated_v2_session_cwd() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let user_settings = root.path().join("user/settings.json");
        std::fs::create_dir_all(user_settings.parent().unwrap()).unwrap();
        std::fs::write(
            &user_settings,
            r#"{"customModels":[{"displayName":"DeepSeek V4","model":"priced-model","provider":"openai","baseUrl":"https://d.invalid"}]}"#,
        )
        .unwrap();
        let settings_body = r#"{"model":"custom:DeepSeek-V4-0","tokenUsage":{"inputTokens":100,"outputTokens":20}}"#;
        let prices = PriceBook::from_litellm_json(
            r#"{"priced-model":{"input_cost_per_token":0.001,"output_cost_per_token":0.002}}"#,
        );

        let no_header = root.path().join("no-header.settings.json");
        std::fs::write(&no_header, settings_body).unwrap();

        let wrong_version = root.path().join("wrong-version.settings.json");
        std::fs::write(&wrong_version, settings_body).unwrap();
        std::fs::write(
            root.path().join("wrong-version.jsonl"),
            serde_json::json!({"type": "session_start", "version": 1, "cwd": cwd}).to_string(),
        )
        .unwrap();

        let valid = root.path().join("valid.settings.json");
        std::fs::write(&valid, settings_body).unwrap();
        std::fs::write(
            root.path().join("valid.jsonl"),
            serde_json::json!({"type": "session_start", "version": 2, "cwd": cwd}).to_string(),
        )
        .unwrap();

        let user_settings_str = user_settings.to_string_lossy().into_owned();
        let env = BTreeMap::from([("RIMZ_DROID_SETTINGS".to_owned(), user_settings_str)]);
        crate::utils::env::with_frame(env, cwd.clone(), || {
            let missing = parse(&no_header, &prices);
            assert!(
                missing.entries.is_empty(),
                "custom spend without sibling jsonl should abstain: {:?}",
                missing.entries
            );
            let bad = parse(&wrong_version, &prices);
            assert!(
                bad.entries.is_empty(),
                "custom spend with non-v2 header should abstain: {:?}",
                bad.entries
            );
            let ok = parse(&valid, &prices);
            assert_eq!(ok.entries.len(), 1, "expected 1 entry: {:?}", ok.entries);
            assert_eq!(ok.entries[0].model.as_deref(), Some("priced-model"));
            assert_eq!(ok.origin.as_deref(), Some(cwd.as_path()));
            assert!((ok.entries[0].cost_usd - 0.14).abs() < 1e-12);
        });
    }
}
