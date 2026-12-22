use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

const FAST_MULTIPLIER_OVERRIDES_JSON: &str = include_str!("fast-multiplier-overrides.json");
const CACHE_RATE_RATIOS_JSON: &str = include_str!("cache-rate-ratios.json");

#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub(super) struct CacheRatios {
    #[serde(default)]
    pub cache_write: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct Overrides<T> {
    #[serde(default)]
    exact: HashMap<String, T>,
    #[serde(default)]
    normalized_prefix: HashMap<String, T>,
}

pub(super) fn multiplier_for(model: &str) -> Option<f64> {
    static OVERRIDES: OnceLock<Overrides<f64>> = OnceLock::new();
    OVERRIDES
        .get_or_init(|| {
            parse(
                FAST_MULTIPLIER_OVERRIDES_JSON,
                "fast-multiplier-overrides.json",
            )
        })
        .lookup(model)
}

pub(super) fn cache_ratios_for(model: &str) -> CacheRatios {
    static RATIOS: OnceLock<Overrides<CacheRatios>> = OnceLock::new();
    RATIOS
        .get_or_init(|| parse(CACHE_RATE_RATIOS_JSON, "cache-rate-ratios.json"))
        .lookup(model)
        .unwrap_or_default()
}

fn parse<T: Default + for<'de> Deserialize<'de>>(json: &str, name: &str) -> Overrides<T> {
    // The JSON is compiled in via include_str! and parsed by unit tests.
    serde_json::from_str(json).unwrap_or_else(|err| panic!("parse embedded {name}: {err}"))
}

impl<T: Copy> Overrides<T> {
    fn lookup(&self, model: &str) -> Option<T> {
        if let Some(value) = self.exact.get(&model.trim().to_ascii_lowercase()) {
            return Some(*value);
        }
        super::normalize(model).split(['/', ':']).find_map(|part| {
            self.normalized_prefix
                .iter()
                .filter(|(base, _)| matches_model_suffix(part, base))
                .max_by_key(|(base, _)| base.len())
                .map(|(_, value)| *value)
        })
    }
}

fn matches_model_suffix(part: &str, base: &str) -> bool {
    part.match_indices(base).any(|(index, _)| {
        let mut rest = part[index + base.len()..].split('-');
        let ends = rest.next() == Some("");
        let bumps_version = rest.next().is_some_and(|next| {
            matches!(next.len(), 1 | 2) && next.bytes().all(|byte| byte.is_ascii_digit())
        });
        let starts = !part[..index].ends_with(|ch: char| ch.is_ascii_alphanumeric());
        starts && ends && !bumps_version
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiplier_matches_exact_and_normalized_suffixes() {
        assert_eq!(multiplier_for("gpt-5.5"), Some(2.5));
        assert_eq!(
            multiplier_for("openrouter/anthropic/claude-opus-4.7"),
            Some(6.0)
        );
        assert_eq!(multiplier_for("claude-opus-4-70"), None);
    }

    #[test]
    fn lookup_ignores_case_needs_a_word_start_and_takes_the_longest_base() {
        assert_eq!(cache_ratios_for("GPT-5").cache_write, Some(1.0));
        assert_eq!(multiplier_for("GPT-5.5"), Some(2.5));
        assert_eq!(cache_ratios_for("mygpt-5").cache_write, None);
        for _ in 0..32 {
            let overrides: Overrides<f64> = parse(
                r#"{"normalized_prefix": {"gpt": 1.0, "gpt-oss": 2.0}}"#,
                "overlapping bases",
            );
            assert_eq!(overrides.lookup("gpt-oss-120b"), Some(2.0));
        }
    }

    #[test]
    fn cache_ratios_cover_the_families_upstream_leaves_silent() {
        assert_eq!(cache_ratios_for("gpt-5").cache_write, Some(1.0));
        assert_eq!(cache_ratios_for("gpt-5.4-mini").cache_write, Some(1.0));
        assert_eq!(cache_ratios_for("gpt-5-2025-08-07").cache_write, Some(1.0));
        assert_eq!(
            cache_ratios_for("gpt-5.4-mini-2026-03-17").cache_write,
            Some(1.0)
        );
        for later in ["gpt-5.6", "gpt-5.6-sol", "openai/gpt-5.10"] {
            assert_eq!(cache_ratios_for(later).cache_write, None, "{later}");
        }
        assert_eq!(cache_ratios_for("gpt-5").cache_read, None);
        assert_eq!(cache_ratios_for("qwen3-coder-plus").cache_read, Some(0.2));
        assert_eq!(cache_ratios_for("qwen3-coder-flash").cache_read, Some(0.2));
        assert_eq!(cache_ratios_for("qwen3-coder-plus").cache_write, None);

        assert_eq!(
            cache_ratios_for("qwen3-coder-30b-a3b-instruct").cache_read,
            None
        );
        assert_eq!(cache_ratios_for("claude-sonnet-4-6").cache_write, None);
    }
}
