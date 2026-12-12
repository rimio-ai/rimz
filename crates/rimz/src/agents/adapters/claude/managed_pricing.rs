//! Claude enterprise contracted-rate settings.

use std::collections::BTreeMap;
use std::fs;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::agents::pricing::{PriceBook, Pricing};

const PER_MILLION: f64 = 1_000_000.0;
const MAX_RATE_PER_MTOK: f64 = 10_000.0;
const MAX_MULTIPLIER: f64 = 10.0;

#[derive(Clone, Debug, Default, PartialEq)]
struct ManagedPricing {
    multiplier: Option<f64>,
    overrides: BTreeMap<String, ManagedRates>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ManagedRates {
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct FileStamp {
    path: PathBuf,
    modified: SystemTime,
    len: u64,
}

#[derive(Clone, Debug)]
struct LoadedPricing {
    pricing: Option<ManagedPricing>,
    fingerprint: Option<String>,
}

type ManagedPricingMemo = Option<(PathBuf, Vec<FileStamp>, Arc<LoadedPricing>)>;
type OverlayMemo = Option<(Arc<()>, String, Arc<PriceBook>)>;

#[derive(Default)]
struct ManagedPricingCache {
    loaded: Mutex<ManagedPricingMemo>,
    overlays: Mutex<OverlayMemo>,
}

static MANAGED_PRICING_CACHE: LazyLock<ManagedPricingCache> =
    LazyLock::new(ManagedPricingCache::default);

pub(super) enum ManagedPriceBook<'a> {
    Borrowed(&'a PriceBook),
    Shared(Arc<PriceBook>),
}

impl Deref for ManagedPriceBook<'_> {
    type Target = PriceBook;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(book) => book,
            Self::Shared(book) => book,
        }
    }
}

pub(super) fn overlay_with_fingerprint(book: &PriceBook) -> (ManagedPriceBook<'_>, Option<String>) {
    #[cfg(test)]
    if crate::agents::pricing::managed_pricing_isolation::is_host_ignored() {
        return (ManagedPriceBook::Borrowed(book), None);
    }
    MANAGED_PRICING_CACHE.overlay_with_fingerprint(book, &managed_settings_root())
}

pub(super) fn combine_fingerprint(base: Option<&str>, managed: Option<&str>) -> Option<String> {
    match (base, managed) {
        (Some(base), Some(managed)) => Some(format!("{base}|claude-managed:{managed}")),
        (Some(base), None) => Some(base.to_owned()),
        (None, Some(managed)) => Some(format!("claude-managed:{managed}")),
        (None, None) => None,
    }
}

#[cfg(test)]
thread_local! {
    static FINGERPRINT_CURRENT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn fingerprint_current() -> Option<String> {
    #[cfg(test)]
    FINGERPRINT_CURRENT_CALLS.with(|calls| calls.set(calls.get() + 1));
    #[cfg(test)]
    if crate::agents::pricing::managed_pricing_isolation::is_host_ignored() {
        return None;
    }
    MANAGED_PRICING_CACHE
        .load(&managed_settings_root())
        .fingerprint
        .clone()
}

impl ManagedPricingCache {
    fn overlay_with_fingerprint<'a>(
        &self,
        book: &'a PriceBook,
        root: &Path,
    ) -> (ManagedPriceBook<'a>, Option<String>) {
        let loaded = self.load(root);
        let Some(pricing) = loaded.pricing.as_ref() else {
            return (ManagedPriceBook::Borrowed(book), None);
        };
        let Some(fingerprint) = loaded.fingerprint.as_deref() else {
            return (
                ManagedPriceBook::Shared(Arc::new(apply(book, pricing))),
                None,
            );
        };
        let identity = book.identity();
        let mut memo = self.overlays.lock().unwrap_or_else(PoisonError::into_inner);
        let overlaid = match memo.as_ref() {
            Some((memo_identity, memo_fingerprint, overlaid))
                if Arc::ptr_eq(memo_identity, &identity) && memo_fingerprint == fingerprint =>
            {
                Arc::clone(overlaid)
            }
            _ => {
                let overlaid = Arc::new(apply(book, pricing));
                *memo = Some((identity, fingerprint.to_owned(), Arc::clone(&overlaid)));
                overlaid
            }
        };
        (
            ManagedPriceBook::Shared(overlaid),
            Some(fingerprint.to_owned()),
        )
    }

    #[cfg(test)]
    fn fingerprint(&self, root: &Path) -> Option<String> {
        self.load(root).fingerprint.clone()
    }

    fn load(&self, root: &Path) -> Arc<LoadedPricing> {
        let files = managed_settings_files(root);
        let stamps: Option<Vec<FileStamp>> = files.iter().map(|path| file_stamp(path)).collect();
        let mut memo = self.loaded.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(stamps) = &stamps
            && let Some((memo_root, memo_stamps, loaded)) = memo.as_ref()
            && memo_root == root
            && memo_stamps == stamps
        {
            return Arc::clone(loaded);
        }

        let (pricing, read_stamps, complete) = read_managed_pricing_with_stamps(&files);
        let fingerprint = pricing
            .as_ref()
            .filter(|_| !read_stamps.is_empty())
            .map(|_| fingerprint(&read_stamps));
        let loaded = Arc::new(LoadedPricing {
            pricing,
            fingerprint,
        });
        if complete {
            *memo = Some((root.to_path_buf(), read_stamps, Arc::clone(&loaded)));
        }
        loaded
    }
}

pub(super) fn managed_settings_root() -> PathBuf {
    #[cfg(test)]
    if let Some(root) = crate::agents::pricing::managed_pricing_isolation::root_override() {
        return root;
    }
    default_managed_settings_root()
}

#[cfg(target_os = "windows")]
fn default_managed_settings_root() -> PathBuf {
    PathBuf::from(r"C:\Program Files\ClaudeCode")
}

#[cfg(target_os = "macos")]
fn default_managed_settings_root() -> PathBuf {
    PathBuf::from("/Library/Application Support/ClaudeCode")
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn default_managed_settings_root() -> PathBuf {
    PathBuf::from("/etc/claude-code")
}

pub(super) fn managed_settings_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let primary = root.join("managed-settings.json");
    if primary.is_file() {
        files.push(primary);
    }

    let mut fragments = fs::read_dir(root.join("managed-settings.d"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        })
        .collect::<Vec<_>>();
    fragments.sort();
    files.extend(fragments);
    files
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = fs::metadata(path).ok()?;
    Some(FileStamp {
        path: path.to_path_buf(),
        modified: metadata.modified().ok()?,
        len: metadata.len(),
    })
}

fn fingerprint(stamps: &[FileStamp]) -> String {
    stamps
        .iter()
        .map(|stamp| {
            let modified_nanos = match stamp.modified.duration_since(UNIX_EPOCH) {
                Ok(after) => after.as_nanos().to_string(),
                Err(before) => format!("-{}", before.duration().as_nanos()),
            };
            format!(
                "{}:{modified_nanos}:{}",
                stamp.path.to_string_lossy(),
                stamp.len
            )
        })
        .collect::<Vec<_>>()
        .join("|")
}

fn read_managed_pricing_with_stamps(
    files: &[PathBuf],
) -> (Option<ManagedPricing>, Vec<FileStamp>, bool) {
    let mut pricing = ManagedPricing::default();
    let mut read_stamps = Vec::with_capacity(files.len());
    let mut complete = true;
    for path in files {
        let stamp = file_stamp(path);
        let Ok(text) = fs::read_to_string(path) else {
            complete = false;
            continue;
        };
        match stamp {
            Some(stamp) => read_stamps.push(stamp),
            None => complete = false,
        }
        if let Ok(root) = serde_json::from_str::<Value>(&text) {
            merge_model_pricing(&mut pricing, &root);
        }
    }
    (
        pricing.has_effect().then_some(pricing),
        read_stamps,
        complete,
    )
}

fn merge_model_pricing(pricing: &mut ManagedPricing, root: &Value) {
    let Some(model_pricing) = root.get("modelPricing").and_then(Value::as_object) else {
        return;
    };
    if let Some(multiplier) = model_pricing
        .get("multiplier")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0 && *value <= MAX_MULTIPLIER)
    {
        pricing.multiplier = Some(multiplier);
    }
    let Some(overrides) = model_pricing.get("overrides").and_then(Value::as_object) else {
        return;
    };
    for (model, value) in overrides {
        let model = model.trim();
        if model.is_empty() {
            continue;
        }
        if let Some(rates) = managed_rates(value) {
            pricing.overrides.insert(model.to_owned(), rates);
        }
    }
}

fn managed_rates(value: &Value) -> Option<ManagedRates> {
    let object = value.as_object()?;
    Some(ManagedRates {
        input: rate(object.get("input")?)?,
        output: rate(object.get("output")?)?,
        cache_read: rate(object.get("cacheRead")?)?,
        cache_write: rate(object.get("cacheWrite")?)?,
    })
}

fn rate(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|value| value.is_finite() && *value >= 0.0 && *value <= MAX_RATE_PER_MTOK)
}

impl ManagedPricing {
    fn has_effect(&self) -> bool {
        self.multiplier.is_some_and(|multiplier| multiplier != 1.0) || !self.overrides.is_empty()
    }
}

fn apply(book: &PriceBook, managed: &ManagedPricing) -> PriceBook {
    let multiplier = managed.multiplier.unwrap_or(1.0);
    let overrides = managed.overrides.iter().map(|(model, rates)| {
        let mut price = Pricing {
            input: rates.input / PER_MILLION,
            output: rates.output / PER_MILLION,
            cache_read: rates.cache_read / PER_MILLION,
            cache_create: rates.cache_write / PER_MILLION,
            cache_create_1h: Some(rates.cache_write / PER_MILLION),
            cache_read_explicit: true,
            max_input_tokens: book
                .exact_price(model)
                .and_then(|price| price.max_input_tokens),
            ..Pricing::empty()
        };
        scale_rates(&mut price, multiplier);
        (model.clone(), price)
    });
    book.derive_with_exact_overrides(
        move |mut price| {
            scale_rates(&mut price, multiplier);
            price
        },
        overrides,
    )
}

fn scale_rates(price: &mut Pricing, multiplier: f64) {
    price.input *= multiplier;
    price.output *= multiplier;
    price.cache_read *= multiplier;
    price.cache_create *= multiplier;
    price.cache_create_1h = price.cache_create_1h.map(|rate| rate * multiplier);
    price.input_above_200k = price.input_above_200k.map(|rate| rate * multiplier);
    price.output_above_200k = price.output_above_200k.map(|rate| rate * multiplier);
    price.cache_create_above_200k = price.cache_create_above_200k.map(|rate| rate * multiplier);
    price.cache_read_above_200k = price.cache_read_above_200k.map(|rate| rate * multiplier);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::pricing::TokenSplit;
    use crate::agents::spending::SpendParse;
    use std::io::Write as _;

    #[test]
    fn managed_settings_merge_valid_fields_and_ignore_invalid_rows() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("managed-settings.json"),
            r#"{
                "modelPricing": {
                    "multiplier": 0.8,
                    "overrides": {
                        "claude-base": {"input": 10, "output": 20, "cacheRead": 1, "cacheWrite": 12},
                        "missing-field": {"input": 1, "output": 2, "cacheRead": 0.1},
                        "out-of-range": {"input": 1, "output": 10001, "cacheRead": 0.1, "cacheWrite": 1.2}
                    }
                }
            }"#,
        )
        .unwrap();
        let fragments = dir.path().join("managed-settings.d");
        fs::create_dir(&fragments).unwrap();
        fs::write(
            fragments.join("10-pricing.json"),
            r#"{"modelPricing":{"overrides":{"claude-base":{"input":5,"output":6,"cacheRead":0.5,"cacheWrite":7}}}}"#,
        )
        .unwrap();
        fs::write(
            fragments.join("20-discount.json"),
            r#"{"modelPricing":{"multiplier":0.5}}"#,
        )
        .unwrap();
        fs::write(fragments.join("ignored.txt"), "not json").unwrap();

        let pricing = read_managed_pricing_with_stamps(&managed_settings_files(dir.path()))
            .0
            .unwrap();
        assert_eq!(pricing.multiplier, Some(0.5));
        assert_eq!(
            pricing.overrides.get("claude-base"),
            Some(&ManagedRates {
                input: 5.0,
                output: 6.0,
                cache_read: 0.5,
                cache_write: 7.0,
            })
        );
        assert!(!pricing.overrides.contains_key("missing-field"));
        assert!(!pricing.overrides.contains_key("out-of-range"));
    }

    #[test]
    fn invalid_multiplier_bounds_do_not_replace_a_valid_value() {
        let mut pricing = ManagedPricing::default();
        for valid in [0.75, 1.5, 10.0] {
            merge_model_pricing(
                &mut pricing,
                &serde_json::json!({"modelPricing": {"multiplier": valid}}),
            );
            assert_eq!(pricing.multiplier, Some(valid));
        }
        for invalid in [0.0, -0.1, 10.01, 10_001.0] {
            merge_model_pricing(
                &mut pricing,
                &serde_json::json!({"modelPricing": {"multiplier": invalid}}),
            );
        }
        assert_eq!(pricing.multiplier, Some(10.0));
    }

    #[test]
    fn load_cache_reuses_and_invalidates_overlays_from_an_injected_root() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("managed-settings.json");
        fs::write(
            &settings,
            r#"{"modelPricing":{"overrides":{"claude-base":{"input":6,"output":12,"cacheRead":0.6,"cacheWrite":7.5}}}}"#,
        )
        .unwrap();
        let cache = ManagedPricingCache::default();
        let book = PriceBook::from_litellm_json(
            r#"{"claude-base":{"input_cost_per_token":0.00001,"output_cost_per_token":0.00002}}"#,
        );

        let (ManagedPriceBook::Shared(first), first_fp) =
            cache.overlay_with_fingerprint(&book, dir.path())
        else {
            panic!("managed settings produce an overlay");
        };
        let first_fingerprint = first_fp.unwrap();
        assert_eq!(
            cache.fingerprint(dir.path()).as_deref(),
            Some(first_fingerprint.as_str())
        );
        assert_eq!(first.exact_price("claude-base").unwrap().input, 0.000006);
        let (ManagedPriceBook::Shared(reused), reused_fp) =
            cache.overlay_with_fingerprint(&book, dir.path())
        else {
            panic!("managed settings produce a cached overlay");
        };
        assert!(Arc::ptr_eq(&first, &reused));
        assert_eq!(reused_fp.as_deref(), Some(first_fingerprint.as_str()));
        assert_eq!(
            combine_fingerprint(Some("base"), reused_fp.as_deref()),
            Some(format!("base|claude-managed:{first_fingerprint}"))
        );

        fs::write(
            settings,
            r#"{"modelPricing":{"overrides":{"claude-base":{"input":16,"output":12,"cacheRead":0.6,"cacheWrite":7.5}}}}"#,
        )
        .unwrap();
        let (ManagedPriceBook::Shared(updated), updated_fp) =
            cache.overlay_with_fingerprint(&book, dir.path())
        else {
            panic!("changed settings produce a new overlay");
        };
        assert_ne!(updated_fp.as_deref(), Some(first_fingerprint.as_str()));
        assert!(!Arc::ptr_eq(&first, &updated));
        assert_eq!(updated.exact_price("claude-base").unwrap().input, 0.000016);
    }

    #[test]
    fn unreadable_fragment_is_not_memoized_and_loads_once_readable() {
        let dir = tempfile::tempdir().unwrap();
        let override_json = |input| {
            format!(
                r#"{{"modelPricing":{{"overrides":{{"claude-base":{{"input":{input},"output":12,"cacheRead":0.6,"cacheWrite":7.5}}}}}}}}"#
            )
        };
        fs::write(dir.path().join("managed-settings.json"), override_json(6)).unwrap();
        let fragment = dir.path().join("managed-settings.d").join("10-extra.json");
        fs::create_dir(fragment.parent().unwrap()).unwrap();
        let valid = override_json(16);
        // Invalid UTF-8 fails `fs::read_to_string` even as root while keeping
        // the file's `(mtime, len)` stamp reproducible once valid bytes land.
        fs::write(&fragment, vec![0xff; valid.len()]).unwrap();
        let mtime = fs::metadata(&fragment).unwrap().modified().unwrap();
        let failed_stamp = file_stamp(&fragment);
        let cache = ManagedPricingCache::default();
        let book = PriceBook::from_litellm_json(
            r#"{"claude-base":{"input_cost_per_token":0.00001,"output_cost_per_token":0.00002}}"#,
        );
        let (partial, partial_fp) = cache.overlay_with_fingerprint(&book, dir.path());
        assert_eq!(partial.exact_price("claude-base").unwrap().input, 0.000006);
        fs::write(&fragment, &valid).unwrap();
        fs::File::options()
            .write(true)
            .open(&fragment)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(mtime))
            .unwrap();
        assert_eq!(file_stamp(&fragment), failed_stamp);
        let (full, full_fp) = cache.overlay_with_fingerprint(&book, dir.path());
        assert_ne!(partial_fp, full_fp);
        assert_eq!(full.exact_price("claude-base").unwrap().input, 0.000016);

        let pre_epoch_dir = tempfile::tempdir().unwrap();
        let pre_epoch_file = pre_epoch_dir.path().join("managed-settings.json");
        fs::write(&pre_epoch_file, override_json(6)).unwrap();
        let pre_epoch_time = UNIX_EPOCH - std::time::Duration::from_secs(60);
        if fs::File::options()
            .write(true)
            .open(&pre_epoch_file)
            .and_then(|file| file.set_times(fs::FileTimes::new().set_modified(pre_epoch_time)))
            .is_ok()
        {
            let (pre_epoch_book, _) = cache.overlay_with_fingerprint(&book, pre_epoch_dir.path());
            assert_eq!(
                pre_epoch_book.exact_price("claude-base").unwrap().input,
                0.000006
            );
        }
    }

    #[test]
    fn overlay_scales_list_rates_and_replaces_exact_models() {
        let book = PriceBook::from_litellm_json(
            r#"{
                "claude-base": {
                    "input_cost_per_token": 0.00001,
                    "output_cost_per_token": 0.00002,
                    "cache_read_input_token_cost": 0.000001,
                    "cache_creation_input_token_cost": 0.000012,
                    "max_input_tokens": 1000000,
                    "fast_mode_multiplier": 2
                },
                "claude-other": {
                    "input_cost_per_token": 0.000004,
                    "output_cost_per_token": 0.000008
                }
            }"#,
        );
        let managed = ManagedPricing {
            multiplier: Some(0.5),
            overrides: BTreeMap::from([(
                "claude-base".to_owned(),
                ManagedRates {
                    input: 6.0,
                    output: 12.0,
                    cache_read: 0.6,
                    cache_write: 7.5,
                },
            )]),
        };

        let overlaid = apply(&book, &managed);
        let exact = overlaid.exact_price("claude-base").unwrap();
        assert_eq!(exact.input, 3.0 / PER_MILLION);
        assert_eq!(exact.output, 6.0 / PER_MILLION);
        assert_eq!(exact.cache_read, 0.3 / PER_MILLION);
        assert_eq!(exact.cache_create, 3.75 / PER_MILLION);
        assert_eq!(exact.cache_create_1h, Some(3.75 / PER_MILLION));
        assert_eq!(exact.fast_multiplier, 1.0);
        assert_eq!(exact.max_input_tokens, Some(1_000_000));
        assert_eq!(
            overlaid.exact_price("claude-other").unwrap().input,
            0.000002
        );
        assert_eq!(
            overlaid.price("claude-base-via-gateway").unwrap().input,
            0.000005,
            "an exact override does not lend its rate through fuzzy lookup"
        );
        assert!(overlaid.exact_price("claude-unknown").is_none());
        assert_eq!(
            exact.cost_of(TokenSplit {
                cache_write_1h: 1_000_000,
                ..TokenSplit::default()
            }),
            3.75,
            "managed cacheWrite prices both cache-write durations"
        );
    }

    #[test]
    fn sqlite_overlay_scales_fuzzy_rates_without_lending_exact_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prices.sqlite");
        crate::agents::pricing::testkit::seed_cache_at(
            &path,
            r#"{"claude-base":{"input_cost_per_token":0.00001,"output_cost_per_token":0.00002,"max_input_tokens":1000000}}"#,
        );
        assert!(fs::read(&path).unwrap().starts_with(b"SQLite format 3\0"));
        let base = crate::agents::pricing::cached_book(&path);
        let overlaid = apply(
            &base,
            &ManagedPricing {
                multiplier: Some(0.5),
                overrides: BTreeMap::from([(
                    "contract-only".to_owned(),
                    ManagedRates {
                        input: 6.0,
                        output: 12.0,
                        cache_read: 0.6,
                        cache_write: 7.5,
                    },
                )]),
            },
        );
        assert_eq!(
            overlaid.price("claude-base-via-gateway").unwrap().input,
            0.000005
        );
        assert_eq!(overlaid.price("contract-only").unwrap().input, 0.000003);
        assert!(overlaid.price("contract-only-via-gateway").is_none());
        assert_eq!(
            overlaid
                .exact_price("claude-base")
                .unwrap()
                .max_input_tokens,
            Some(1_000_000)
        );
    }

    #[test]
    fn transcript_spend_uses_contracted_override() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut file = fs::File::create(&path).unwrap();
        writeln!(
            file,
            r#"{{"timestamp":"2026-01-01T10:00:00Z","requestId":"req-1","message":{{"id":"msg-1","model":"claude-managed","usage":{{"input_tokens":1000000,"output_tokens":1000000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}}}}"#
        )
        .unwrap();
        let managed = ManagedPricing {
            multiplier: None,
            overrides: BTreeMap::from([(
                "claude-managed".to_owned(),
                ManagedRates {
                    input: 2.0,
                    output: 4.0,
                    cache_read: 0.2,
                    cache_write: 2.5,
                },
            )]),
        };
        let prices = apply(&PriceBook::default(), &managed);

        let SpendParse {
            entries, cursor, ..
        } = super::super::spend::parse_claude_spend(
            &path,
            None,
            &prices,
            Some("managed-fp".into()),
        );
        assert_eq!(
            cursor
                .state_as::<super::super::spend::ClaudeSpendState>()
                .pricing_fingerprint
                .as_deref(),
            Some("managed-fp")
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].cost_usd, 6.0);
        assert_eq!(
            prices
                .exact_price("claude-managed")
                .unwrap()
                .cost_of(TokenSplit::new(1_000_000, 1_000_000)),
            6.0
        );
    }

    #[test]
    fn pre_epoch_settings_install_reprices_cached_transcript_once() {
        let dir = tempfile::tempdir().unwrap();
        let _managed = crate::agents::pricing::managed_pricing_isolation::with_root_override(
            dir.path().to_path_buf(),
        );
        let book = PriceBook::from_litellm_json(
            r#"{"claude-base":{"input_cost_per_token":0.00001,"output_cost_per_token":0.00002}}"#,
        );
        let walk_dir = tempfile::tempdir().unwrap();
        let transcript = walk_dir.path().join("session.jsonl");
        fs::write(
            &transcript,
            "{\"timestamp\":\"2025-06-15T12:00:00Z\",\"requestId\":\"req-1\",\"message\":{\"id\":\"msg-1\",\"model\":\"claude-base\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":1000}}}\n",
        )
        .unwrap();
        let claude = crate::agents::definition_by_kind("claude").unwrap();
        let files = [crate::agents::spending::SpendingFile {
            adapter: claude,
            login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                "claude",
            )),
            path: transcript,
        }];
        let cache_path = walk_dir.path().join("spending.json");
        let history = crate::disk::paths::SpendingHistoryPaths::under(walk_dir.path());
        let origin_overrides = std::collections::HashMap::new();
        let spec = crate::agents::spending::HeadlineSpec::default();
        let req = crate::agents::spending::WalkRequest {
            history: &history,
            files: &files,
            prices: &book,
            now_secs: 1_750_000_000,
            origin_overrides: &origin_overrides,
            user_inputs: &[],
            scope: None,
            spec: &spec,
        };
        let mut walker = crate::agents::spending::SpendingWalker::new();
        let unmanaged = walker.walk(&cache_path, &req, &mut crate::agents::spending::SilentWalk);
        assert_eq!(unmanaged.stats.parse_jobs, 1);

        let settings = dir.path().join("managed-settings.json");
        fs::write(
            &settings,
            r#"{"modelPricing":{"overrides":{"claude-base":{"input":6,"output":12,"cacheRead":0.6,"cacheWrite":7.5}}}}"#,
        )
        .unwrap();
        let pre_epoch_time = UNIX_EPOCH - std::time::Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&settings)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(pre_epoch_time))
            .unwrap();

        let installed = walker.walk(&cache_path, &req, &mut crate::agents::spending::SilentWalk);
        assert_eq!(installed.stats.parse_jobs, 1);
        let settled = walker.walk(&cache_path, &req, &mut crate::agents::spending::SilentWalk);
        assert_eq!(settled.stats.parse_jobs, 0);

        let cache = ManagedPricingCache::default();
        let (_, overlay_fp) = cache.overlay_with_fingerprint(&book, dir.path());
        assert!(overlay_fp.is_some());
        assert_eq!(cache.fingerprint(dir.path()), overlay_fp);
    }

    #[test]
    fn warm_walk_resolves_managed_pricing_once_across_multiple_claude_files() {
        let dir = tempfile::tempdir().unwrap();
        let managed_dir = dir.path().join("managed");
        fs::create_dir(&managed_dir).unwrap();
        fs::write(
            managed_dir.join("managed-settings.json"),
            r#"{"modelPricing":{"overrides":{"claude-base":{"input":6,"output":12,"cacheRead":0.6,"cacheWrite":7.5}}}}"#,
        )
        .unwrap();
        let _managed =
            crate::agents::pricing::managed_pricing_isolation::with_root_override(managed_dir);
        let claude = crate::agents::definition_by_kind("claude").unwrap();
        let files: Vec<_> = (0..5)
            .map(|index| {
                let path = dir.path().join(format!("session-{index}.jsonl"));
                fs::write(
                    &path,
                    format!(
                        "{{\"timestamp\":\"2025-06-15T12:00:00Z\",\"requestId\":\"req-{index}\",\"message\":{{\"id\":\"msg-{index}\",\"model\":\"claude-base\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":1000}}}}}}\n"
                    ),
                )
                .unwrap();
                crate::agents::spending::SpendingFile {
                    adapter: claude,
                    login: crate::ids::LoginKey::default_for(
                        crate::ids::AgentKind::new_unchecked("claude"),
                    ),
                    path,
                }
            })
            .collect();
        let book = PriceBook::from_litellm_json(
            r#"{"claude-base":{"input_cost_per_token":0.00001,"output_cost_per_token":0.00002}}"#,
        );
        let cache_path = dir.path().join("spending.json");
        let history = crate::disk::paths::SpendingHistoryPaths::under(dir.path());
        let origin_overrides = std::collections::HashMap::new();
        let spec = crate::agents::spending::HeadlineSpec::default();
        let req = crate::agents::spending::WalkRequest {
            history: &history,
            files: &files,
            prices: &book,
            now_secs: 1_750_000_000,
            origin_overrides: &origin_overrides,
            user_inputs: &[],
            scope: None,
            spec: &spec,
        };
        let mut walker = crate::agents::spending::SpendingWalker::new();
        let cold = walker.walk(&cache_path, &req, &mut crate::agents::spending::SilentWalk);
        assert_eq!(cold.stats.parse_jobs, 5);

        FINGERPRINT_CURRENT_CALLS.with(|calls| calls.set(0));
        let warm = walker.walk(&cache_path, &req, &mut crate::agents::spending::SilentWalk);
        assert_eq!(warm.stats.parse_jobs, 0);
        assert_eq!(FINGERPRINT_CURRENT_CALLS.with(std::cell::Cell::get), 1);
    }
}
