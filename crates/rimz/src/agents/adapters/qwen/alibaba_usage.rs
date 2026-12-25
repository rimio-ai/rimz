use jiff::Timestamp;
use serde::Serialize;
use serde_json::{Map, Value};

use super::selection::{AlibabaRegion, SelectedProvider, Selection};
use crate::agents::context::{AgentRateLimits, RateLimitWindow, WindowAmount, WindowSource};
use crate::agents::credits::{OAuthHttpErr, oauth_http_post_json};
use crate::agents::{AccountUsageProbe, AccountUsageSnapshot, HttpErrKind};

const ACTION: &str = "zeldaEasy.broadscope-bailian.codingPlan.queryCodingPlanInstanceInfoV2";
const PRODUCT: &str = "broadscope-bailian";
const API: &str = "queryCodingPlanInstanceInfoV2";
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("Alibaba Coding Plan API key rejected")]
    AuthRejected,
    #[error("Alibaba Coding Plan API-key quota is unavailable for this region")]
    Unsupported,
    #[error("Alibaba Coding Plan quota request throttled")]
    Throttled,
    #[error("Alibaba Coding Plan quota HTTP {kind} (host {host})")]
    Http { kind: HttpErrKind, host: String },
    #[error("Alibaba Coding Plan quota schema drift ({shape})")]
    Schema { shape: String },
}

pub(super) fn probe(selection: Selection) -> AccountUsageProbe {
    let identity = selection.account_usage_identity();
    let SelectedProvider::Alibaba(region) = selection.provider else {
        return AccountUsageProbe::Unsupported;
    };
    match fetch(region, &selection.credential, oauth_http_post_json) {
        Ok(snapshot) => AccountUsageProbe::Found { identity, snapshot },
        Err(Error::AuthRejected) => {
            tracing::debug!(provider = "qwen", "Alibaba Coding Plan API key rejected");
            AccountUsageProbe::NoCredentials(identity)
        }
        Err(Error::Unsupported | Error::Throttled) => AccountUsageProbe::Unsupported,
        Err(error) => {
            tracing::warn!(
                tags.operation = "oauth_usage",
                tags.provider = "qwen",
                error = &error as &dyn std::error::Error,
                "OAuth account usage fetch failed",
            );
            AccountUsageProbe::Failed(identity)
        }
    }
}

fn fetch(
    region: AlibabaRegion,
    api_key: &str,
    post: impl FnOnce(
        &str,
        &[(&str, String)],
        &RequestBody<'static>,
        &str,
    ) -> Result<String, OAuthHttpErr>,
) -> Result<AccountUsageSnapshot, Error> {
    let request = RequestMetadata::for_region(region);
    let headers = request.headers(api_key);
    let body = RequestBody {
        query: QueryRequest {
            commodity_code: request.commodity_code,
        },
    };
    let url = request.url();
    let observed_at = crate::agents::account::probe_now();
    let response = post(
        &url,
        &headers,
        &body,
        "Qwen Alibaba Coding Plan quota fetch",
    )
    .map_err(|error| match error.kind {
        kind if kind.is_auth_rejected() => Error::AuthRejected,
        HttpErrKind::Status(404) => Error::Unsupported,
        HttpErrKind::Status(429) => Error::Throttled,
        kind => Error::Http {
            kind,
            host: error.host,
        },
    })?;
    parse_response(&response, observed_at)
}

struct RequestMetadata {
    host: &'static str,
    region_id: &'static str,
    commodity_code: &'static str,
    referer: &'static str,
}

impl RequestMetadata {
    fn for_region(region: AlibabaRegion) -> Self {
        match region {
            AlibabaRegion::International => Self {
                host: "modelstudio.console.alibabacloud.com",
                region_id: "ap-southeast-1",
                commodity_code: "sfm_codingplan_public_intl",
                referer: "https://modelstudio.console.alibabacloud.com/ap-southeast-1/?tab=globalset#/efm/coding_plan",
            },
            AlibabaRegion::China => Self {
                host: "bailian.console.aliyun.com",
                region_id: "cn-beijing",
                commodity_code: "sfm_codingplan_public_cn",
                referer: "https://bailian.console.aliyun.com/cn-beijing/?tab=model#/efm/coding_plan",
            },
        }
    }

    fn url(&self) -> String {
        format!(
            "https://{}/data/api.json?action={ACTION}&product={PRODUCT}&api={API}&currentRegionId={}",
            self.host, self.region_id
        )
    }

    fn headers(&self, api_key: &str) -> Vec<(&'static str, String)> {
        vec![
            ("Accept", "application/json".to_owned()),
            ("Authorization", format!("Bearer {api_key}")),
            ("x-api-key", api_key.to_owned()),
            ("X-DashScope-API-Key", api_key.to_owned()),
            ("Origin", format!("https://{}", self.host)),
            ("Referer", self.referer.to_owned()),
            ("User-Agent", USER_AGENT.to_owned()),
        ]
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RequestBody<'a> {
    #[serde(rename = "queryCodingPlanInstanceInfoRequest")]
    query: QueryRequest<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QueryRequest<'a> {
    commodity_code: &'a str,
}

fn parse_response(body: &str, observed_at: Timestamp) -> Result<AccountUsageSnapshot, Error> {
    let root: Value = serde_json::from_str(body).map_err(|_| Error::Schema {
        shape: "invalid-json".to_owned(),
    })?;
    let root_object = root.as_object().ok_or_else(|| Error::Schema {
        shape: "non-object".to_owned(),
    })?;
    classify_response_error(root_object)?;
    let payload = known_payload(root_object)?.ok_or_else(|| Error::Schema {
        shape: safe_shape(root_object),
    })?;

    let instances = value_for(
        &payload,
        &["codingPlanInstanceInfos", "coding_plan_instance_infos"],
    )
    .and_then(Value::as_array);
    let selected = match instances {
        Some(instances) => select_instance(instances)?,
        None => None,
    };
    let plan = selected.and_then(plan_name).or_else(|| plan_name(&payload));
    let active = selected.is_some_and(explicitly_active)
        || (instances.is_none() && explicitly_active(&payload));
    let quota = selected.and_then(quota_info).or_else(|| {
        instances
            .is_none_or(|items| items.len() <= 1)
            .then(|| quota_info(&payload))
            .flatten()
    });

    let mut windows = Vec::new();
    if let Some(quota) = quota {
        push_window(
            &mut windows,
            quota,
            &["per5HourUsedQuota", "perFiveHourUsedQuota"],
            FIVE_HOUR_TOTAL_KEYS,
            &[
                "per5HourQuotaNextRefreshTime",
                "perFiveHourQuotaNextRefreshTime",
            ],
            300,
            observed_at,
        );
        push_window(
            &mut windows,
            quota,
            &["perWeekUsedQuota"],
            WEEK_TOTAL_KEYS,
            &["perWeekQuotaNextRefreshTime"],
            10_080,
            observed_at,
        );
        push_window(
            &mut windows,
            quota,
            &["perBillMonthUsedQuota", "perMonthUsedQuota"],
            MONTH_TOTAL_KEYS,
            &[
                "perBillMonthQuotaNextRefreshTime",
                "perMonthQuotaNextRefreshTime",
            ],
            43_200,
            observed_at,
        );
    }
    if windows.is_empty() && !(active && plan.is_some()) {
        return Err(Error::Schema {
            shape: safe_shape(&payload),
        });
    }
    Ok(AccountUsageSnapshot {
        rate_limits: (!windows.is_empty()).then_some(AgentRateLimits { windows }),
        plan,
        ..Default::default()
    })
}

fn known_payload(root: &Map<String, Value>) -> Result<Option<Map<String, Value>>, Error> {
    if has_usage_shape(root) {
        return Ok(Some(root.clone()));
    }
    let Some(data) = root.get("data").and_then(parse_object_value) else {
        return Ok(None);
    };
    classify_response_error(&data)?;
    if has_usage_shape(&data) {
        return Ok(Some(data));
    }
    let Some(success) = data
        .get("successResponse")
        .or_else(|| data.get("success_response"))
        .and_then(parse_object_value)
    else {
        return Ok(None);
    };
    classify_response_error(&success)?;
    if has_usage_shape(&success) {
        return Ok(Some(success));
    }
    let Some(body) = success.get("body").and_then(parse_object_value) else {
        return Ok(None);
    };
    classify_response_error(&body)?;
    Ok(has_usage_shape(&body).then_some(body))
}

fn parse_object_value(value: &Value) -> Option<Map<String, Value>> {
    if let Some(value) = value.as_object() {
        return Some(value.clone());
    }
    let parsed: Value = serde_json::from_str(value.as_str()?).ok()?;
    Some(parsed.as_object()?.clone())
}

fn has_usage_shape(object: &Map<String, Value>) -> bool {
    [
        "codingPlanInstanceInfos",
        "coding_plan_instance_infos",
        "codingPlanQuotaInfo",
        "coding_plan_quota_info",
    ]
    .iter()
    .any(|key| object.contains_key(*key))
}

fn select_instance(instances: &[Value]) -> Result<Option<&Map<String, Value>>, Error> {
    let objects = instances
        .iter()
        .filter_map(Value::as_object)
        .collect::<Vec<_>>();
    let active = objects
        .iter()
        .copied()
        .filter(|object| explicitly_active(object))
        .collect::<Vec<_>>();
    match (objects.as_slice(), active.as_slice()) {
        (_, [selected, ..]) => Ok(Some(selected)),
        ([only], []) if !explicitly_inactive(only) => Ok(Some(only)),
        ([], []) => Ok(None),
        _ => Err(Error::Schema {
            shape: format!("instances={};active={}", objects.len(), active.len()),
        }),
    }
}

fn explicitly_active(object: &Map<String, Value>) -> bool {
    value_for(object, &["status", "instanceStatus"])
        .and_then(Value::as_str)
        .is_some_and(|status| matches!(status.to_ascii_uppercase().as_str(), "ACTIVE" | "VALID"))
        || value_for(object, &["isActive", "active"]).and_then(Value::as_bool) == Some(true)
}

fn explicitly_inactive(object: &Map<String, Value>) -> bool {
    value_for(object, &["status", "instanceStatus"])
        .and_then(Value::as_str)
        .is_some_and(|status| {
            matches!(
                status.to_ascii_uppercase().as_str(),
                "EXPIRED" | "INVALID" | "INACTIVE" | "DISABLED" | "TERMINATED" | "STOPPED"
            )
        })
        || value_for(object, &["isActive", "active"]).and_then(Value::as_bool) == Some(false)
}

fn plan_name(object: &Map<String, Value>) -> Option<String> {
    value_for(object, &["planName", "instanceName", "packageName"])
        .and_then(Value::as_str)
        .and_then(crate::agents::non_empty_trimmed)
}

const FIVE_HOUR_TOTAL_KEYS: &[&str] = &["per5HourTotalQuota", "perFiveHourTotalQuota"];
const WEEK_TOTAL_KEYS: &[&str] = &["perWeekTotalQuota"];
const MONTH_TOTAL_KEYS: &[&str] = &["perBillMonthTotalQuota", "perMonthTotalQuota"];

fn quota_info(object: &Map<String, Value>) -> Option<&Map<String, Value>> {
    value_for(object, &["codingPlanQuotaInfo", "coding_plan_quota_info"])
        .and_then(Value::as_object)
        .or_else(|| {
            [FIVE_HOUR_TOTAL_KEYS, WEEK_TOTAL_KEYS, MONTH_TOTAL_KEYS]
                .into_iter()
                .any(|keys| {
                    value_for(object, keys)
                        .and_then(quota_amount)
                        .is_some_and(|limit| limit > 0)
                })
                .then_some(object)
        })
}

fn push_window(
    windows: &mut Vec<RateLimitWindow>,
    quota: &Map<String, Value>,
    used_keys: &[&str],
    total_keys: &[&str],
    reset_keys: &[&str],
    duration_mins: u32,
    observed_at: Timestamp,
) {
    let Some(limit) = value_for(quota, total_keys)
        .and_then(quota_amount)
        .filter(|limit| *limit > 0)
    else {
        return;
    };
    let amount = value_for(quota, used_keys)
        .and_then(quota_amount)
        .map(|used| WindowAmount { used, limit });
    windows.push(RateLimitWindow {
        used_percentage: amount.map(WindowAmount::used_percentage),
        amount,
        resets_at: value_for(quota, reset_keys).and_then(timestamp),
        duration_mins: Some(duration_mins),
        observed_at: Some(observed_at),
        source: WindowSource::Authoritative,
        fixed_period: duration_mins == 43_200,
        ..Default::default()
    });
}

fn value_for<'a>(object: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| object.get(*key))
}

fn quota_amount(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .or_else(|| {
            number(value)
                .filter(|count| *count >= 0.0 && *count < u64::MAX as f64)
                .map(|count| count as u64)
        })
}

fn number(value: &Value) -> Option<f64> {
    let number = value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())?;
    number.is_finite().then_some(number)
}

fn timestamp(value: &Value) -> Option<Timestamp> {
    if let Some(number) = number(value) {
        let seconds = if number >= 1_000_000_000_000.0 {
            (number / 1000.0) as i64
        } else {
            number as i64
        };
        return Timestamp::from_second(seconds).ok();
    }
    value.as_str()?.parse().ok()
}

fn classify_response_error(object: &Map<String, Value>) -> Result<(), Error> {
    let status = value_for(object, &["statusCode", "status_code", "code"]);
    let numeric_status = status.and_then(number);
    if let Some(code) = numeric_status
        && code != 0.0
        && code != 200.0
    {
        return Err(match code as u16 {
            401 | 403 => Error::AuthRejected,
            404 => Error::Unsupported,
            429 => Error::Throttled,
            _ => Error::Schema {
                shape: format!("provider-status={code}"),
            },
        });
    }
    let numeric_ok = matches!(numeric_status, Some(0.0 | 200.0));
    let code = status
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let message = value_for(object, &["message", "msg", "statusMessage"])
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if code.contains("unauthor")
        || code.contains("invalidcredential")
        || message.contains("unauthorized")
        || message.contains("invalid api key")
    {
        return Err(Error::AuthRejected);
    }
    if code.contains("throttl")
        || code.contains("toomanyrequest")
        || message.contains("too many requests")
        || message.contains("throttl")
    {
        return Err(Error::Throttled);
    }
    if code.contains("login")
        || message.contains("console session")
        || message.contains("api key mode may be unavailable")
        || message.contains("login")
        || message.contains("log in")
    {
        return Err(Error::Unsupported);
    }
    if !numeric_ok && !code.is_empty() && code != "success" && code != "ok" {
        return Err(Error::Schema {
            shape: "provider-code".to_owned(),
        });
    }
    Ok(())
}

fn safe_shape(object: &Map<String, Value>) -> String {
    format!("object-fields={}", object.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_windows_are_stamped_before_the_request() {
        let mut sent_at = None;
        let snapshot = fetch(AlibabaRegion::International, "test-key", |_, _, _, _| {
            sent_at = Some(Timestamp::now());
            Ok(json!({
                "codingPlanQuotaInfo": {
                    "per5HourUsedQuota": 10, "per5HourTotalQuota": 100,
                    "perWeekUsedQuota": 20, "perWeekTotalQuota": 100
                }
            })
            .to_string())
        })
        .unwrap();
        let windows = snapshot.rate_limits.unwrap().windows;
        assert_eq!(windows.len(), 2);
        let stamp = windows[0].observed_at.unwrap();
        assert!(
            stamp <= sent_at.unwrap(),
            "{stamp} is after request {sent_at:?}"
        );
        assert_eq!(windows[1].observed_at, Some(stamp));
    }

    #[test]
    fn region_request_metadata_is_fixed() {
        for (region, host, region_id, commodity, referer) in [
            (
                AlibabaRegion::International,
                "modelstudio.console.alibabacloud.com",
                "ap-southeast-1",
                "sfm_codingplan_public_intl",
                "https://modelstudio.console.alibabacloud.com/ap-southeast-1/?tab=globalset#/efm/coding_plan",
            ),
            (
                AlibabaRegion::China,
                "bailian.console.aliyun.com",
                "cn-beijing",
                "sfm_codingplan_public_cn",
                "https://bailian.console.aliyun.com/cn-beijing/?tab=model#/efm/coding_plan",
            ),
        ] {
            let request = RequestMetadata::for_region(region);
            assert_eq!(request.host, host);
            assert_eq!(
                request.url(),
                format!(
                    "https://{host}/data/api.json?action={ACTION}&product={PRODUCT}&api={API}&currentRegionId={region_id}"
                )
            );
            assert_eq!(request.commodity_code, commodity);
            assert_eq!(request.referer, referer);
            let body = RequestBody {
                query: QueryRequest {
                    commodity_code: request.commodity_code,
                },
            };
            assert_eq!(
                serde_json::to_value(body).unwrap(),
                json!({"queryCodingPlanInstanceInfoRequest":{"commodityCode":commodity}})
            );
            let headers = request.headers("sentinel-secret");
            let header = |name| {
                headers
                    .iter()
                    .find_map(|(header, value)| (*header == name).then_some(value.as_str()))
            };
            assert_eq!(header("Accept"), Some("application/json"));
            assert_eq!(header("Authorization"), Some("Bearer sentinel-secret"));
            assert_eq!(header("x-api-key"), Some("sentinel-secret"));
            assert_eq!(header("X-DashScope-API-Key"), Some("sentinel-secret"));
            assert_eq!(header("Origin"), Some(format!("https://{host}").as_str()));
            assert_eq!(header("Referer"), Some(referer));
            assert_eq!(header("User-Agent"), Some(USER_AGENT));
        }
    }

    #[test]
    fn parses_active_instance_and_all_windows() {
        let body = json!({
            "data": {
                "codingPlanInstanceInfos": [
                    {"status":"EXPIRED","planName":"Old"},
                    {"status":"ACTIVE","planName":"Pro","codingPlanQuotaInfo":{
                        "per5HourUsedQuota":"25","per5HourTotalQuota":"100",
                        "per5HourQuotaNextRefreshTime":"2030-01-01T00:00:00Z",
                        "perWeekUsedQuota":50,"perWeekTotalQuota":200,
                        "perWeekQuotaNextRefreshTime":1893456000000_i64,
                        "perBillMonthUsedQuota":3,"perBillMonthTotalQuota":10,
                        "perBillMonthQuotaNextRefreshTime":1893456000
                    }}
                ]
            }
        });
        let snapshot = parse_response(&body.to_string(), Timestamp::UNIX_EPOCH).unwrap();
        assert_eq!(snapshot.plan.as_deref(), Some("Pro"));
        let windows = snapshot.rate_limits.unwrap().windows;
        assert_eq!(
            windows
                .iter()
                .map(|window| (window.duration_mins, window.fixed_period))
                .collect::<Vec<_>>(),
            [
                (Some(300), false),
                (Some(10_080), false),
                (Some(43_200), true)
            ]
        );
        assert_eq!(windows[0].used_percentage, Some(25));
        assert_eq!(windows[2].used_percentage, Some(30));
        let amounts: Vec<_> = windows
            .iter()
            .map(|window| serde_json::to_value(window).unwrap()["amount"].clone())
            .collect();
        assert_eq!(
            amounts,
            [
                json!({"used":25,"limit":100}),
                json!({"used":50,"limit":200}),
                json!({"used":3,"limit":10})
            ]
        );
    }

    #[test]
    fn integer_request_amounts_do_not_exhaust_a_window_below_the_cap() {
        let now = Timestamp::from_second(2_000_000_000).unwrap();
        let actual: Vec<_> = [json!("995"), json!(1000), json!(1001), json!(999.5)]
            .into_iter()
            .map(|used| {
                let quota = json!({"used":used,"limit":1000});
                let mut windows = Vec::new();
                push_window(
                    &mut windows,
                    quota.as_object().unwrap(),
                    &["used"],
                    &["limit"],
                    &["reset"],
                    43_200,
                    now,
                );
                let window = &windows[0];
                (
                    window.used_percentage,
                    window.is_spent(),
                    serde_json::to_value(window).unwrap()["amount"].clone(),
                )
            })
            .collect();
        assert_eq!(
            actual,
            [
                (Some(99), false, json!({"used":995,"limit":1000})),
                (Some(100), true, json!({"used":1000,"limit":1000})),
                (Some(100), true, json!({"used":1001,"limit":1000})),
                (Some(99), false, json!({"used":999,"limit":1000}))
            ]
        );
    }

    #[test]
    fn parses_known_nested_string_envelope_and_plan_only_success() {
        let payload = json!({
            "codingPlanInstanceInfos":[{"status":"VALID","planName":"Starter"}]
        });
        let body = json!({
            "data": {"successResponse": {"body": payload.to_string()}}
        });
        let snapshot = parse_response(&body.to_string(), Timestamp::UNIX_EPOCH).unwrap();
        assert_eq!(snapshot.plan.as_deref(), Some("Starter"));
        assert!(snapshot.rate_limits.is_none());
    }

    #[test]
    fn rejects_login_and_unknown_success_without_secrets() {
        assert!(matches!(
            parse_response(
                r#"{"data":{"code":"ConsoleNeedLogin"}}"#,
                Timestamp::UNIX_EPOCH,
            ),
            Err(Error::Unsupported)
        ));
        let error = parse_response(
            r#"{"sentinel-secret":"body","data":{"unexpected":true}}"#,
            Timestamp::UNIX_EPOCH,
        )
        .unwrap_err();
        assert!(!error.to_string().contains("body"));
        assert!(!error.to_string().contains("sentinel-secret"));
    }

    #[test]
    fn classifies_provider_auth_unavailable_and_throttle_responses() {
        for (body, expected) in [
            (r#"{"statusCode":403}"#, "auth"),
            (r#"{"statusCode":404}"#, "unsupported"),
            (r#"{"statusCode":"Throttling.User"}"#, "throttled"),
            (
                r#"{"message":"API key mode may be unavailable for this account"}"#,
                "unsupported",
            ),
        ] {
            let error = parse_response(body, Timestamp::UNIX_EPOCH).unwrap_err();
            assert!(
                matches!(
                    (expected, error),
                    ("auth", Error::AuthRejected)
                        | ("unsupported", Error::Unsupported)
                        | ("throttled", Error::Throttled)
                ),
                "wrong classification for {body}"
            );
        }
    }

    #[test]
    fn negative_and_fractional_quota_amounts_follow_parser_rules() {
        let now = Timestamp::from_second(2_000_000_000).unwrap();

        for neg_used in [json!(-5), json!("-5"), json!(-5.5)] {
            let quota = json!({"used": neg_used, "limit": 100});
            let mut windows = Vec::new();
            push_window(
                &mut windows,
                quota.as_object().unwrap(),
                &["used"],
                &["limit"],
                &["reset"],
                300,
                now,
            );
            assert_eq!(windows.len(), 1, "used={neg_used}");
            assert_eq!(windows[0].used_percentage, None, "used={neg_used}");
            assert_eq!(
                serde_json::to_value(&windows[0]).unwrap()["amount"],
                Value::Null,
                "used={neg_used}"
            );
        }

        for neg_limit in [json!(-10), json!("-10")] {
            let quota = json!({"used": 5, "limit": neg_limit});
            let mut dropped = Vec::new();
            push_window(
                &mut dropped,
                quota.as_object().unwrap(),
                &["used"],
                &["limit"],
                &["reset"],
                300,
                now,
            );
            assert!(dropped.is_empty(), "limit={neg_limit}");
        }

        for (used, limit, expected_pct, expected_amount) in [
            (
                json!("12.5"),
                json!(100),
                Some(12),
                json!({"used": 12, "limit": 100}),
            ),
            (
                json!(12.9),
                json!(100),
                Some(12),
                json!({"used": 12, "limit": 100}),
            ),
            (
                json!(10),
                json!("100.5"),
                Some(10),
                json!({"used": 10, "limit": 100}),
            ),
        ] {
            let quota = json!({"used": used, "limit": limit});
            let mut out = Vec::new();
            push_window(
                &mut out,
                quota.as_object().unwrap(),
                &["used"],
                &["limit"],
                &["reset"],
                300,
                now,
            );
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].used_percentage, expected_pct);
            assert_eq!(
                serde_json::to_value(&out[0]).unwrap()["amount"],
                expected_amount
            );
        }
    }

    #[test]
    fn accepts_padded_or_decimal_success_codes_and_inline_five_hour_quotas() {
        for status_field in [
            json!({"statusCode": " 200 "}),
            json!({"statusCode": "200.0"}),
            json!({"code": " 0 "}),
            json!({"code": "0.0"}),
            json!({"code": " success "}),
        ] {
            let mut body = status_field.as_object().unwrap().clone();
            body.insert(
                "codingPlanQuotaInfo".to_owned(),
                json!({"per5HourUsedQuota": 5, "per5HourTotalQuota": 100}),
            );
            let snapshot =
                parse_response(&Value::Object(body).to_string(), Timestamp::UNIX_EPOCH).unwrap();
            assert_eq!(snapshot.rate_limits.unwrap().windows.len(), 1);
        }

        assert!(matches!(
            parse_response(
                r#"{"statusCode":" 200 ","message":"unauthorized","codingPlanQuotaInfo":{"per5HourUsedQuota":5,"per5HourTotalQuota":100}}"#,
                Timestamp::UNIX_EPOCH,
            ),
            Err(Error::AuthRejected)
        ));

        for instance in [
            json!({"status": "ACTIVE", "perFiveHourUsedQuota": 10, "perFiveHourTotalQuota": 100}),
            json!({"status": "ACTIVE", "perWeekUsedQuota": 20, "perWeekTotalQuota": 200}),
        ] {
            let body = json!({"codingPlanInstanceInfos": [instance]}).to_string();
            let snapshot = parse_response(&body, Timestamp::UNIX_EPOCH).unwrap();
            assert_eq!(
                snapshot.rate_limits.unwrap().windows.len(),
                1,
                "instance={body}"
            );
        }

        let null_inline_body = json!({
            "codingPlanInstanceInfos": [{"status": "ACTIVE", "perWeekTotalQuota": null}],
            "codingPlanQuotaInfo": {"per5HourUsedQuota": 5, "per5HourTotalQuota": 100}
        })
        .to_string();
        let fallback_snapshot = parse_response(&null_inline_body, Timestamp::UNIX_EPOCH).unwrap();
        let fallback_windows = fallback_snapshot.rate_limits.unwrap().windows;
        assert_eq!(fallback_windows.len(), 1);
        assert_eq!(fallback_windows[0].duration_mins, Some(300));
        assert_eq!(
            fallback_windows[0].amount,
            Some(WindowAmount {
                used: 5,
                limit: 100,
            })
        );
    }
}
