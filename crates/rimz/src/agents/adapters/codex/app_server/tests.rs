use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::agents::{
    AgentCost, AgentRateLimits, AgentTokenUsage, ExtraCredits, LocalContextRefresh, LocalSpendFold,
    RateLimitWindow, ResetCredits, TranscriptStat,
};
use crate::{RuntimePaths, WorkspaceId};

struct CannedTransport {
    results: HashMap<&'static str, Value>,
    sequences: HashMap<&'static str, Vec<Value>>,
    faults: HashMap<&'static str, fn() -> AppServerErr>,
    trace: Option<(&'static str, Trace)>,
    calls: Vec<String>,
    params: Vec<Value>,
    notifications: Vec<Value>,
}

impl CannedTransport {
    fn new() -> Self {
        let results = HashMap::from([
            (
                "initialize",
                json!({
                    "userAgent": "rimz/0.135.0 (Ubuntu 25.4.0; x86_64) xterm-256color",
                    "codexHome": "/home/u/.codex",
                    "platformFamily": "unix",
                    "platformOs": "linux"
                }),
            ),
            ("account/rateLimits/read", json!({})),
            ("thread/read", json!({})),
            ("thread/list", json!({ "data": [] })),
        ]);
        Self {
            results,
            sequences: HashMap::new(),
            faults: HashMap::new(),
            trace: None,
            calls: Vec::new(),
            params: Vec::new(),
            notifications: Vec::new(),
        }
    }

    fn with(mut self, method: &'static str, result: Value) -> Self {
        self.results.insert(method, result);
        self
    }

    fn with_sequence(mut self, method: &'static str, results: Vec<Value>) -> Self {
        self.sequences.insert(method, results);
        self
    }

    fn faulting(mut self, method: &'static str, err: fn() -> AppServerErr) -> Self {
        self.faults.insert(method, err);
        self
    }

    fn failing(self, method: &'static str) -> Self {
        self.faulting(method, || AppServerErr::JsonRpc {
            code: -32000,
            message: "boom".to_owned(),
        })
    }

    /// The broker answers `method` without naming the expected child.
    fn unconfirmed(self, method: &'static str) -> Self {
        self.faulting(method, || AppServerErr::Unconfirmed)
    }

    /// Record every request and notification as `<label>:<call>` in `trace`.
    fn traced(mut self, label: &'static str, trace: &Trace) -> Self {
        self.trace = Some((label, Rc::clone(trace)));
        self
    }

    fn record(&mut self, call: String) {
        if let Some((label, trace)) = &self.trace {
            trace.borrow_mut().push(format!("{label}:{call}"));
        }
        self.calls.push(call);
    }
}

type Trace = Rc<RefCell<Vec<String>>>;

impl JsonRpcTransport for CannedTransport {
    fn request(&mut self, method: &str, params: Value) -> Result<Value, AppServerErr> {
        self.record(method.to_owned());
        self.params.push(params);
        if let Some(err) = self.faults.get(method) {
            return Err(err());
        }
        if let Some(results) = self.sequences.get_mut(method)
            && !results.is_empty()
        {
            return Ok(results.remove(0));
        }
        Ok(self.results.get(method).cloned().unwrap_or(Value::Null))
    }

    fn notify_frame(&mut self, frame: &Value) -> Result<(), AppServerErr> {
        let method = frame["method"].as_str().unwrap();
        self.record(format!("notify:{method}"));
        self.notifications.push(frame.clone());
        Ok(())
    }
}

fn observe_canned(
    transport: CannedTransport,
    session: Option<&str>,
    model: Option<&str>,
) -> AppServerObservation {
    let mut client = CodexAppServer::new(transport);
    client.handshake().unwrap();
    client.observe(session, model, ts(), false).unwrap()
}

fn observe_rate_limits(result: Value) -> AppServerObservation {
    observe_canned(
        CannedTransport::new().with("account/rateLimits/read", result),
        None,
        None,
    )
}

fn rate_limits_result() -> Value {
    json!({
        "rateLimits": {
            "limitId": "codex",
            "primary": { "usedPercent": 12, "windowDurationMins": 300, "resetsAt": 1_780_092_691_i64 },
            "secondary": { "usedPercent": 88, "windowDurationMins": 10080, "resetsAt": 1_780_186_207_i64 },
            "planType": " team "
        }
    })
}

fn model_list_result() -> Value {
    json!({
        "data": [
            { "id": "gpt-5.5-codex", "model": "gpt-5.5-codex", "displayName": "GPT-5.5 Codex",
              "defaultReasoningEffort": "high", "isDefault": true, "description": "", "hidden": false,
              "supportedReasoningEfforts": [] },
            { "id": "o4-mini", "model": "o4-mini", "displayName": "o4-mini",
              "defaultReasoningEffort": "medium", "isDefault": false, "description": "", "hidden": false,
              "supportedReasoningEfforts": [] }
        ]
    })
}

#[test]
fn model_catalog_follows_pages_and_preserves_resolution_fields() {
    let transport = CannedTransport::new().with_sequence("model/list", vec![
        json!({"data": [{"id": "gpt-6-sol", "hidden": false, "upgrade": "gpt-6.1-sol", "supportedReasoningEfforts": [{"reasoningEffort": "ultra", "description": "maximum"}]}], "nextCursor": "page2"}),
        json!({"data": [{"id": "gpt-6.1-sol", "hidden": false}, {"id": "gpt-reserve", "hidden": true}], "nextCursor": null}),
    ]);
    let mut client = CodexAppServer::new(transport);
    let entries = client.model_catalog().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].upgrade.as_deref(), Some("gpt-6.1-sol"));
    assert_eq!(entries[0].efforts, ["ultra"]);
    assert!(entries[2].hidden);
    assert_eq!(
        client.transport.params,
        [
            json!({"includeHidden": true}),
            json!({"includeHidden": true, "cursor": "page2"})
        ]
    );
}

fn ts() -> Timestamp {
    Timestamp::from_second(1_780_000_000).unwrap()
}

#[test]
fn handshake_initializes_then_acknowledges_before_reads() {
    let transport = CannedTransport::new()
        .with("account/rateLimits/read", rate_limits_result())
        .with("model/list", model_list_result());
    let mut client = CodexAppServer::new(transport);
    client.handshake().unwrap();
    let _ = client
        .observe(None, Some("gpt-5.5-codex"), ts(), false)
        .unwrap()
        .context;

    assert_eq!(client.transport.calls[0], "initialize");
    assert_eq!(client.transport.calls[1], "notify:initialized");
    assert_eq!(
        client.transport.notifications,
        [json!({"jsonrpc": "2.0", "method": "initialized", "params": {}})]
    );
    assert!(
        client
            .transport
            .calls
            .iter()
            .position(|c| c == "account/rateLimits/read")
            .unwrap()
            > 1
    );
}

#[test]
fn initialize_without_ack_params_omits_the_key() {
    let mut transport = CannedTransport::new();
    transport::initialize(&mut transport, None).unwrap();
    assert_eq!(transport.calls, ["initialize", "notify:initialized"]);
    assert_eq!(
        transport.notifications,
        [json!({"jsonrpc": "2.0", "method": "initialized"})]
    );
}

#[test]
fn rate_limits_and_account_shapes_map_tolerantly() {
    let ctx = observe_rate_limits(rate_limits_result()).context;
    let limits = ctx.rate_limits.expect("rate limits present");
    assert_eq!(limits.windows.len(), 2);
    assert_eq!(limits.windows[0].duration_mins, Some(300));
    assert_eq!(limits.windows[0].used_percentage, Some(12));
    assert_eq!(
        limits.windows[0].resets_at,
        Timestamp::from_second(1_780_092_691).ok()
    );
    assert_eq!(limits.windows[1].duration_mins, Some(10080));
    assert_eq!(limits.windows[1].used_percentage, Some(88));
    let account = ctx.account.expect("account from planType");
    assert_eq!(account.plan.as_deref(), Some("team"));
    assert_eq!(account.metered, Some(true));

    let ctx = observe_rate_limits(json!({
        "rateLimits": {
            "primary": { "usedPercent": 0, "windowDurationMins": 43800, "resetsAt": 1_783_005_867_i64 },
            "secondary": null,
            "planType": "team"
        }
    }))
    .context;
    let limits = ctx.rate_limits.expect("single window");
    assert_eq!(limits.windows.len(), 2);
    assert_eq!(limits.windows[0].duration_mins, Some(300));
    assert!(limits.windows[0].lifted);
    assert_eq!(limits.windows[1].duration_mins, Some(43800));
    assert_eq!(limits.windows[1].used_percentage, Some(0));
    assert_eq!(
        limits.windows[1].resets_at,
        Timestamp::from_second(1_783_005_867).ok()
    );

    let limits = observe_rate_limits(json!({
        "rateLimits": {
            "primary": { "usedPercent": 250 },
            "secondary": { "usedPercent": -5 }
        }
    }))
    .context
    .rate_limits
    .unwrap();
    assert_eq!(limits.windows[0].used_percentage, Some(100));
    assert_eq!(limits.windows[0].duration_mins, None);
    assert_eq!(limits.windows[1].used_percentage, Some(0));
    assert_eq!(limits.windows[1].duration_mins, None);

    let ctx = observe_rate_limits(json!({ "rateLimits": {} })).context;
    assert_eq!(ctx.account, None);
    assert_eq!(ctx.rate_limits, None);
}

#[test]
fn rate_limits_response_maps_credits_balance_at_root_or_inside_rate_limits() {
    for (label, result, expected) in [
        (
            "root credits",
            json!({ "rateLimits": {}, "credits": { "balance": 12.5 } }),
            ExtraCredits::known(None, Some(0.5), None),
        ),
        (
            "nested credits",
            json!({ "rateLimits": { "credits": { "balance": "7.25" } } }),
            ExtraCredits::known(None, Some(0.29), None),
        ),
        (
            "credits convert to dollars",
            json!({ "rateLimits": {}, "credits": { "balance": 62_500 } }),
            ExtraCredits::known(None, Some(2_500.0), None),
        ),
    ] {
        assert_eq!(
            observe_rate_limits(result)
                .account_usage()
                .unwrap()
                .extra_credits,
            Some(expected),
            "{label}"
        );
    }

    assert_eq!(
        observe_rate_limits(json!({ "rateLimits": {}, "credits": { "balance": "not money" } }))
            .account_usage()
            .unwrap()
            .extra_credits,
        None
    );

    let observation = observe_rate_limits(json!({
        "rateLimits": { "primary": { "usedPercent": 42, "windowDurationMins": 300 } },
        "credits": { "balance": true }
    }));
    assert_eq!(observation.account_usage().unwrap().extra_credits, None);
    assert_eq!(
        observation
            .context
            .rate_limits
            .expect("windows survive malformed credits")
            .windows[0]
            .used_percentage,
        Some(42)
    );
}

#[test]
fn rate_limits_response_maps_credit_state_fields() {
    for (label, result, expected) in [
        (
            "disabled camelCase",
            json!({ "rateLimits": {}, "credits": { "hasCredits": false } }),
            ExtraCredits::Disabled,
        ),
        (
            "disabled snake_case",
            json!({ "rateLimits": {}, "credits": { "has_credits": false } }),
            ExtraCredits::Disabled,
        ),
        (
            "unlimited",
            json!({ "rateLimits": {}, "credits": { "unlimited": true } }),
            ExtraCredits::Unlimited,
        ),
        (
            "exhausted",
            json!({ "rateLimits": {}, "credits": { "overageLimitReached": true, "balance": 12.5 } }),
            ExtraCredits::known(None, Some(0.0), None),
        ),
        (
            "nested fallback over malformed root",
            json!({
                "rateLimits": { "credits": { "hasCredits": false } },
                "credits": { "balance": true }
            }),
            ExtraCredits::Disabled,
        ),
    ] {
        assert_eq!(
            observe_rate_limits(result)
                .account_usage()
                .unwrap()
                .extra_credits,
            Some(expected),
            "{label}"
        );
    }
}

#[test]
fn rate_limits_response_maps_reset_credit_summary() {
    let credits = observe_rate_limits(json!({
        "rateLimits": {},
        "rateLimitResetCredits": {
            "availableCount": 3,
            "credits": [
                { "status": "available", "expiresAt": 1_780_000_200_i64 },
                { "status": "redeemed", "expiresAt": 1_780_000_100_i64 },
                { "status": "available", "expiresAt": 1_780_000_300_i64 }
            ]
        }
    }))
    .account_usage()
    .unwrap()
    .reset_credits;
    assert_eq!(
        credits,
        Some(ResetCredits {
            count: 3,
            soonest_expiry: Timestamp::from_second(1_780_000_200).ok(),
            expiries: [1_780_000_200, 1_780_000_300]
                .into_iter()
                .filter_map(|seconds| Timestamp::from_second(seconds).ok())
                .collect(),
            effect: crate::agents::RedeemEffect::RestartsWindow,
            grants: Vec::new(),
        })
    );

    assert_eq!(
        observe_rate_limits(json!({
            "rateLimits": {},
            "rateLimitResetCredits": { "availableCount": 0, "credits": null }
        }))
        .account_usage()
        .unwrap()
        .reset_credits,
        Some(ResetCredits {
            count: 0,
            soonest_expiry: None,
            expiries: Vec::new(),
            effect: crate::agents::RedeemEffect::RestartsWindow,
            grants: Vec::new(),
        })
    );
}

#[test]
fn context_enrichment_reads_model_thread_version_and_survives_partial_failures() {
    let ctx = observe_canned(
        CannedTransport::new().with("model/list", model_list_result()),
        None,
        Some("gpt-5.5-codex"),
    )
    .context;
    assert_eq!(ctx.model_id.as_deref(), Some("gpt-5.5-codex"));
    assert_eq!(ctx.model_display_name.as_deref(), Some("GPT-5.5 Codex"));
    assert_eq!(ctx.effort, None);
    assert_eq!(ctx.agent_version.as_deref(), Some("0.135.0"));

    let mut client = CodexAppServer::new(CannedTransport::new().with(
        "thread/read",
        json!({
            "thread": { "id": "sess-1", "preview": "Create a TUI", "name": "TUI prototype" }
        }),
    ));
    client.handshake().unwrap();
    let ctx = client
        .observe(Some("sess-1"), None, ts(), false)
        .unwrap()
        .context;
    assert_eq!(ctx.session_preview.as_deref(), Some("Create a TUI"));
    assert_eq!(ctx.session_name.as_deref(), Some("TUI prototype"));
    assert!(
        !client.transport.calls.iter().any(|c| c == "thread/list"),
        "direct preview skips the list fallback"
    );

    let ctx = observe_canned(
        CannedTransport::new().with(
            "thread/read",
            json!({ "thread": { "id": "sess-1", "preview": "  Create a TUI \n", "name": "   " } }),
        ),
        Some("sess-1"),
        None,
    )
    .context;
    assert_eq!(ctx.session_preview.as_deref(), Some("Create a TUI"));
    assert_eq!(ctx.session_name, None);

    let ctx = observe_canned(
        CannedTransport::new()
            .with(
                "thread/read",
                json!({ "thread": { "id": "sess-1", "name": "TUI prototype" } }),
            )
            .with(
                "thread/list",
                json!({
                    "data": [
                        { "id": "older", "preview": "Ignore me" },
                        { "id": "thread-fork", "sessionId": "sess-1", "preview": "Create a TUI" }
                    ]
                }),
            ),
        Some("sess-1"),
        None,
    )
    .context;
    assert_eq!(ctx.session_preview.as_deref(), Some("Create a TUI"));
    assert_eq!(ctx.session_name.as_deref(), Some("TUI prototype"));

    let obs = observe_canned(
        CannedTransport::new()
            .failing("account/rateLimits/read")
            .with("model/list", model_list_result()),
        None,
        Some("o4-mini"),
    );
    assert!(obs.account_usage().is_none());
    assert_eq!(obs.context.rate_limits, None);
    assert_eq!(obs.context.model_display_name.as_deref(), Some("o4-mini"));
    assert_eq!(obs.context.agent_version.as_deref(), Some("0.135.0"));
    assert_eq!(obs.context.source, "codex");

    for hint in [Some("does-not-exist"), None] {
        assert_eq!(
            observe_canned(
                CannedTransport::new().with("model/list", model_list_result()),
                None,
                hint,
            )
            .context
            .model_display_name,
            None
        );
    }
}

#[test]
fn loaded_thread_parser_accepts_known_shapes_and_errors_on_drift() {
    let transport =
        CannedTransport::new().with("thread/loaded/list", json!({ "data": ["t-1", "t-2"] }));
    let mut client = CodexAppServer::new(transport);
    client.handshake().unwrap();
    assert_eq!(client.loaded_threads().unwrap(), ["t-1", "t-2"]);
    assert!(
        client
            .transport
            .calls
            .iter()
            .any(|c| c == "thread/loaded/list")
    );
    assert_eq!(client.transport.params[1], json!({}));

    for (payload, expected) in [
        (json!({ "data": ["a", "b"] }), vec!["a", "b"]),
        (json!({ "threadIds": ["a", "b"] }), vec!["a", "b"]),
        (json!({ "threads": ["a"] }), vec!["a"]),
        (
            json!({ "threadIds": [{ "id": "a" }, { "threadId": "b" }, { "thread_id": "c" }] }),
            vec!["a", "b", "c"],
        ),
        (json!(["a", "b"]), vec!["a", "b"]),
    ] {
        assert_eq!(parse_loaded_threads(&payload).unwrap().0, expected);
    }
    assert!(
        parse_loaded_threads(&json!({ "data": [], "nextCursor": null }))
            .unwrap()
            .0
            .is_empty()
    );
    assert_eq!(
        parse_loaded_threads(&json!({ "data": ["a"], "nextCursor": "next" }))
            .unwrap()
            .1
            .as_deref(),
        Some("next")
    );

    for payload in [
        json!({ "foo": 1 }),
        json!({}),
        Value::Null,
        json!({ "threadIds": [{ "sessionId": "x" }] }),
        json!({ "threadIds": [{ "id": "a" }, ""] }),
        json!({ "threadIds": ["a", { "sessionId": "x" }] }),
        json!({ "threadIds": [""] }),
        json!([{ "weird": 1 }]),
        json!({ "data": ["a"], "nextCursor": "" }),
        json!({ "data": ["a"], "nextCursor": 123 }),
        json!({ "data": ["a"], "nextCursor": true }),
        json!({ "data": ["a"], "nextCursor": [] }),
        json!({ "data": ["a"], "nextCursor": {} }),
    ] {
        assert!(parse_loaded_threads(&payload).is_err(), "{payload}");
    }
}

#[test]
fn loaded_threads_follows_next_cursor_pages() {
    let transport = CannedTransport::new().with_sequence(
        "thread/loaded/list",
        vec![
            json!({ "data": ["a"], "nextCursor": "page-2" }),
            json!({ "data": ["b"], "nextCursor": null }),
        ],
    );
    let mut client = CodexAppServer::new(transport);
    client.handshake().unwrap();

    assert_eq!(client.loaded_threads().unwrap(), ["a", "b"]);
    assert_eq!(client.transport.params[1], json!({}));
    assert_eq!(client.transport.params[2], json!({ "cursor": "page-2" }));

    for bad_second in [
        json!({ "data": ["b", ""], "nextCursor": null }),
        json!({ "data": ["b"], "nextCursor": 42 }),
    ] {
        let transport = CannedTransport::new().with_sequence(
            "thread/loaded/list",
            vec![
                json!({ "data": ["a"], "nextCursor": "page-2" }),
                bad_second.clone(),
            ],
        );
        let mut client = CodexAppServer::new(transport);
        client.handshake().unwrap();
        assert!(client.loaded_threads().is_err(), "{bad_second}");
    }
}

fn assert_spawn(attempt: &ConnectAttempt) {
    assert!(matches!(attempt, ConnectAttempt::Spawn), "{attempt:?}");
}

fn assert_daemon_ws(attempt: &ConnectAttempt, expected: &Path) {
    match attempt {
        ConnectAttempt::DaemonWs(path) => assert_eq!(path, expected),
        other => panic!("expected daemon websocket attempt, got {other:?}"),
    }
}

#[test]
fn connection_attempts_prefer_warm_paths_before_cold_spawn() {
    let attempts = attempts_for(None, None);
    assert_eq!(attempts.len(), 1);
    assert_spawn(&attempts[0]);

    let daemon = Path::new("/run/codex/app-server-control.sock");
    let attempts = attempts_for(None, Some(daemon));
    assert_eq!(attempts.len(), 2);
    assert_daemon_ws(&attempts[0], daemon);
    assert_spawn(&attempts[1]);

    let broker = Path::new("/run/user/1000/rimz/w/sock/codex-app-server.sock");
    let attempts = attempts_for(Some(broker), Some(daemon));
    assert_eq!(attempts.len(), 3);
    match &attempts[0] {
        ConnectAttempt::Broker(path) => assert_eq!(path, broker),
        other => panic!("broker must come first, got {other:?}"),
    }
    assert_daemon_ws(&attempts[1], daemon);
    assert_spawn(&attempts[2]);

    let attempts = attempts_for(Some(broker), None);
    assert_eq!(attempts.len(), 2);
    match &attempts[0] {
        ConnectAttempt::Broker(path) => assert_eq!(path, broker),
        other => panic!("broker must come first, got {other:?}"),
    }
    assert_spawn(&attempts[1]);
}

#[test]
fn loaded_threads_timeout_uses_only_positive_testkit_milliseconds() {
    let default = Duration::from_secs(2);
    assert_eq!(loaded_threads_timeout(&BTreeMap::new()), default);
    for value in ["invalid", "0"] {
        let env = BTreeMap::from([("RIMZ_TEST_CODEX_LOADED_THREADS_MS".into(), value.into())]);
        assert_eq!(loaded_threads_timeout(&env), default, "{value}");
    }
    let env = BTreeMap::from([("RIMZ_TEST_CODEX_LOADED_THREADS_MS".into(), "30000".into())]);
    assert_eq!(loaded_threads_timeout(&env), Duration::from_secs(30));
}

#[test]
fn daemon_socket_defaults_under_codex_home_and_takes_the_override_verbatim() {
    let env = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    };
    assert_eq!(
        daemon_socket(&env(&[("CODEX_HOME", "/srv/codex"), ("HOME", "/home/u")])),
        Some(PathBuf::from(
            "/srv/codex/app-server-control/app-server-control.sock"
        ))
    );
    assert_eq!(
        daemon_socket(&env(&[("HOME", "/home/u")])),
        Some(PathBuf::from(
            "/home/u/.codex/app-server-control/app-server-control.sock"
        ))
    );
    assert_eq!(
        daemon_socket(&env(&[
            (CODEX_APP_SERVER_SOCK_ENV, "/run/custom.sock"),
            ("CODEX_HOME", "/srv/codex"),
        ])),
        Some(PathBuf::from("/run/custom.sock"))
    );
    assert_eq!(
        daemon_socket(&env(&[
            (CODEX_APP_SERVER_SOCK_ENV, ""),
            ("HOME", "/home/u")
        ])),
        None
    );
}

#[test]
fn catalog_falls_through_a_dead_broker_and_uses_the_remaining_budget() {
    let attempts = attempts_for(Some(Path::new("broker")), None);
    let mut budgets = Vec::new();
    let entries = catalog_from_attempts(
        attempts,
        Instant::now() + Duration::from_secs(2),
        |attempt, remaining| {
            budgets.push(remaining);
            if matches!(attempt, ConnectAttempt::Broker(_)) {
                std::thread::sleep(Duration::from_millis(10));
                Ok(CannedTransport::new().failing("model/list"))
            } else {
                Ok(CannedTransport::new().with("model/list", model_list_result()))
            }
        },
    )
    .unwrap();
    assert_eq!(entries[0].id, "gpt-5.5-codex");
    assert_eq!(budgets.len(), 2);
    assert!(budgets[1] < budgets[0]);
    assert!(budgets[0] <= Duration::from_secs(2));
}

#[test]
fn catalog_stops_at_the_first_success() {
    let mut opened = 0;
    let entries = catalog_from_attempts(
        attempts_for(Some(Path::new("broker")), None),
        Instant::now() + Duration::from_secs(2),
        |_, _| {
            opened += 1;
            Ok(CannedTransport::new().with("model/list", model_list_result()))
        },
    )
    .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(opened, 1);
}

#[test]
fn catalog_exhausted_budget_opens_nothing() {
    let mut opened = 0;
    let result = catalog_from_attempts(attempts_for(None, None), Instant::now(), |_, _| {
        opened += 1;
        Ok(CannedTransport::new())
    });
    assert!(matches!(result, Err(AppServerErr::Timeout)));
    assert_eq!(opened, 0);
}

#[test]
fn catalog_budget_exhausted_by_an_attempt_prevents_the_next_open() {
    let mut opened = 0;
    // The budget leaves room for the first open to start under load; sleeping
    // through the budget it was handed spends the deadline exactly.
    let result = catalog_from_attempts(
        attempts_for(Some(Path::new("broker")), None),
        Instant::now() + Duration::from_secs(1),
        |_, budget| {
            opened += 1;
            std::thread::sleep(budget);
            Err::<CannedTransport, _>(AppServerErr::Closed)
        },
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "broker: codex app-server stream closed before responding"
    );
    assert_eq!(opened, 1);
}

#[test]
fn catalog_error_names_the_last_attempt_tried() {
    let error = catalog_from_attempts(
        attempts_for(Some(Path::new("broker")), Some(Path::new("daemon"))),
        Instant::now() + Duration::from_secs(2),
        |_, _| Ok(CannedTransport::new().failing("initialize")),
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "cold spawn: codex app-server returned error -32000: boom"
    );
}

#[test]
fn app_server_due_uses_app_server_stamp_not_whole_sidecar() {
    let now = Timestamp::now();
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-1",
        crate::agents::AgentContext::new("codex", now),
    );
    assert!(app_server_due(None));
    assert!(
        app_server_due(Some(&record)),
        "a fresh transcript-only sidecar has no app-server stamp and is due"
    );

    record.rate_limits_observed_at = Some(now);
    assert!(!app_server_due(Some(&record)));

    record.rate_limits_observed_at =
        Some(Timestamp::from_second(now.as_second() - REFRESH_THROTTLE_SECS - 1).unwrap());
    assert!(app_server_due(Some(&record)));
}

#[test]
fn app_server_merge_preserves_transcript_owned_fields() {
    let (_dir, runtime) = runtime();
    let app_at = Timestamp::from_second(1_700_000_050).unwrap();
    let observation = app_server_context(app_at);
    write_app_server_context(&runtime, "sess-1", observation.clone());
    seed_transcript_context(&runtime);
    crate::store::agent_context::merge_turn_opened_by(
        &runtime,
        "codex",
        "sess-1",
        vec![crate::ids::MessageId::parse("msg_0123456789abcdef").unwrap()],
    )
    .unwrap();
    write_app_server_context(&runtime, "sess-1", observation);
    assert_merged_context(&runtime, app_at);
}

#[test]
fn app_server_merge_preserves_optional_identity_and_clears_authoritative_fields() {
    let (_dir, runtime) = runtime();
    let first_at = Timestamp::from_second(1_700_000_050).unwrap();
    write_app_server_context(&runtime, "sess-1", app_server_context(first_at));

    let cleared_at = Timestamp::from_second(1_700_000_100).unwrap();
    write_app_server_context(&runtime, "sess-1", AgentContext::new("codex", cleared_at));

    let merged = crate::store::agent_context::read_one(&runtime, "codex", "sess-1").unwrap();
    assert_eq!(merged.context.source, "codex");
    assert_eq!(
        merged.context.session_name.as_deref(),
        Some("TUI prototype")
    );
    assert_eq!(
        merged.context.session_preview.as_deref(),
        Some("Create a TUI")
    );
    assert_eq!(merged.context.model_id.as_deref(), Some("gpt-5"));
    assert_eq!(merged.context.model_display_name, None);
    assert_eq!(merged.context.agent_version, None);
    assert_eq!(merged.context.rate_limits, None);
    assert_eq!(merged.context.account, None);
    assert_eq!(merged.context.observed_at, cleared_at);
    assert_eq!(merged.rate_limits_observed_at, Some(cleared_at));
    assert_eq!(merged.rich_observed_at, None);
}

/// Apply the pure app-server merge under the record lock, the way
/// `rimz agents refresh-context` does.
fn write_app_server_context(runtime: &RuntimePaths, session_id: &str, context: AgentContext) {
    let observed_at = context.observed_at;
    crate::store::agent_context::update_record(
        runtime,
        "codex",
        session_id,
        observed_at,
        |record, _| merge_app_server_context(record, &context),
    )
    .unwrap();
}

fn runtime() -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace, dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    (dir, runtime)
}

fn seed_transcript_context(runtime: &RuntimePaths) {
    let transcript_at = Timestamp::from_second(1_700_000_100).unwrap();
    crate::store::agent_context::merge_local_context(
        runtime,
        crate::agents::spec_by_kind("codex").expect("Codex adapter is registered"),
        "sess-1",
        LocalContextRefresh {
            model_context_limits_key: None,
            context: crate::agents::LocalContextPatch {
                model_id: crate::agents::FieldPatch::Set("gpt-5".to_owned()),
                effort: crate::agents::FieldPatch::Set("xhigh".to_owned()),
                tokens: crate::agents::LocalTokenPatch::PreserveEstablished(Some(
                    transcript_tokens(),
                )),
                cost: crate::agents::FieldPatch::Set(AgentCost {
                    total_cost_usd: Some(0.42),
                    ..AgentCost::default()
                }),
                turn_error: crate::agents::FieldPatch::Clear,
                ..crate::agents::LocalContextPatch::authoritative_current()
            },
            transcript_path: Some("/tmp/rollout.jsonl".to_owned()),
            transcript_stat: Some(TranscriptStat {
                mtime_secs: 10,
                mtime_nanos: 20,
                len: 30,
                companion: None,
            }),
            spend_fold: crate::agents::FieldPatch::Set(LocalSpendFold {
                cursor: crate::agents::spending::SpendCursor::new(42),
                total_usd: 0.42,
                ..LocalSpendFold::default()
            }),
        },
        transcript_at,
    )
    .unwrap();
}

fn transcript_tokens() -> AgentTokenUsage {
    let mut tokens = AgentTokenUsage::from_call_split(Some(200), None, Some(50), Some(50));
    tokens.context_window_size = Some(1000);
    tokens
}

fn app_server_context(app_at: Timestamp) -> AgentContext {
    AgentContext {
        session_name: Some("TUI prototype".to_owned()),
        session_preview: Some("Create a TUI".to_owned()),
        model_id: Some("gpt-5".to_owned()),
        model_display_name: Some("GPT-5".to_owned()),
        effort: Some("high".to_owned()),
        agent_version: Some("1.2.3".to_owned()),
        rate_limits: Some(AgentRateLimits {
            windows: vec![RateLimitWindow {
                used_percentage: Some(55),
                duration_mins: Some(300),
                ..Default::default()
            }],
        }),
        account: Some(AgentAccount {
            plan: Some("pro".to_owned()),
            metered: Some(true),
            ..Default::default()
        }),
        ..AgentContext::new("codex", app_at)
    }
}

fn assert_merged_context(runtime: &RuntimePaths, app_at: Timestamp) {
    let merged = crate::store::agent_context::read_one(runtime, "codex", "sess-1").unwrap();
    assert_eq!(
        merged.context.tokens.as_ref().and_then(|tokens| {
            crate::agents::context::reading::ContextFill::from_reading(
                tokens.reading()?,
                tokens.context_window_size,
            )
            .display_percent()
        }),
        Some(25)
    );
    assert_eq!(
        merged
            .context
            .cost
            .as_ref()
            .and_then(|cost| cost.total_cost_usd),
        Some(0.42)
    );
    assert_eq!(
        merged.transcript_path.as_deref(),
        Some("/tmp/rollout.jsonl")
    );
    assert_eq!(
        merged.transcript_stat,
        Some(TranscriptStat {
            mtime_secs: 10,
            mtime_nanos: 20,
            len: 30,
            companion: None,
        })
    );
    assert_eq!(
        merged.spend_fold.as_ref().map(|fold| fold.total_usd),
        Some(0.42)
    );
    assert_eq!(
        merged.context.turn_opened_by,
        vec![crate::ids::MessageId::parse("msg_0123456789abcdef").unwrap()]
    );
    assert_eq!(merged.context.model_display_name.as_deref(), Some("GPT-5"));
    assert_eq!(
        merged.context.session_preview.as_deref(),
        Some("Create a TUI")
    );
    assert_eq!(
        merged.context.session_name.as_deref(),
        Some("TUI prototype")
    );
    assert_eq!(merged.context.effort.as_deref(), Some("xhigh"));
    assert_eq!(
        merged
            .context
            .rate_limits
            .as_ref()
            .and_then(|limits| limits.windows.first())
            .and_then(|window| window.used_percentage),
        Some(55)
    );
    assert_eq!(merged.rate_limits_observed_at, Some(app_at));
    assert_eq!(merged.rich_observed_at, None);
    assert_eq!(merged.context.observed_at, app_at);
}

fn plan_result(plan: &str) -> Value {
    json!({"rateLimits": {"limitId": "codex", "planType": plan,
        "primary": { "usedPercent": 12, "windowDurationMins": 300, "resetsAt": 1_780_092_691_i64 }}})
}

fn plan_of(observation: &AppServerObservation) -> Option<&str> {
    observation
        .context
        .account
        .as_ref()
        .and_then(|account| account.plan.as_deref())
}

/// Observe through `attempts`, with `make` building each attempt's canned
/// transport; returns the result, the attempts opened, and every call served.
fn observe_ladder_with(
    attempts: Vec<ConnectAttempt>,
    session_id: Option<&str>,
    expect_rate_limits: bool,
    make: impl Fn(&ConnectAttempt, &Trace) -> CannedTransport,
) -> (Result<AppServerObservation, AppServerErr>, Vec<String>) {
    let trace = Trace::default();
    let result = observe_from_attempts(
        attempts,
        |attempt, _| Ok(make(attempt, &trace)),
        session_id,
        Some("gpt-5.5-codex"),
        ts(),
        expect_rate_limits,
    );
    let calls = trace.borrow().clone();
    (result, calls)
}

fn observe_ladder(
    attempts: Vec<ConnectAttempt>,
    session_id: Option<&str>,
    make: impl Fn(&ConnectAttempt, &Trace) -> CannedTransport,
) -> (Result<AppServerObservation, AppServerErr>, Vec<String>) {
    observe_ladder_with(attempts, session_id, false, make)
}

fn served(label: &'static str, plan: &str, trace: &Trace) -> CannedTransport {
    CannedTransport::new()
        .with("account/rateLimits/read", plan_result(plan))
        .with("model/list", model_list_result())
        .traced(label, trace)
}

fn all_attempts() -> Vec<ConnectAttempt> {
    attempts_for(Some(Path::new("broker")), Some(Path::new("daemon")))
}

const HANDSHAKE_AND_READS: [&str; 4] = [
    "initialize",
    "notify:initialized",
    "account/rateLimits/read",
    "model/list",
];

fn calls_of(label: &str, calls: &[String]) -> Vec<String> {
    calls
        .iter()
        .filter_map(|call| call.strip_prefix(label)?.strip_prefix(':'))
        .map(ToOwned::to_owned)
        .collect()
}

#[test]
fn an_unconfirmed_broker_is_skipped_after_its_handshake_request() {
    let (result, calls) = observe_ladder(all_attempts(), None, |attempt, trace| match attempt {
        ConnectAttempt::Broker(_) => served("broker", "wrong", trace).unconfirmed("initialize"),
        ConnectAttempt::DaemonWs(_) => served("daemon", "team", trace),
        ConnectAttempt::Spawn => served("spawn", "spawn", trace),
    });
    assert_eq!(plan_of(&result.unwrap()), Some("team"));
    assert_eq!(calls_of("broker", &calls), ["initialize"]);
    assert_eq!(calls_of("daemon", &calls), HANDSHAKE_AND_READS);
    assert!(calls_of("spawn", &calls).is_empty());
}

#[test]
fn a_broker_that_stops_confirming_mid_read_is_discarded_whole() {
    for failing in ["account/rateLimits/read", "model/list", "thread/read"] {
        let (result, calls) =
            observe_ladder(
                all_attempts(),
                Some("sess-1"),
                |attempt, trace| match attempt {
                    ConnectAttempt::Broker(_) => served("broker", "wrong", trace)
                        .with(
                            "thread/read",
                            json!({"thread": {"id": "sess-1", "name": "wrong"}}),
                        )
                        .unconfirmed(failing),
                    ConnectAttempt::DaemonWs(_) => served("daemon", "team", trace),
                    ConnectAttempt::Spawn => served("spawn", "spawn", trace),
                },
            );
        let observation = result.unwrap();
        assert_eq!(plan_of(&observation), Some("team"), "{failing}");
        assert_eq!(observation.context.session_name, None, "{failing}");
        assert!(
            calls_of("broker", &calls).ends_with(&[failing.to_owned()]),
            "{failing}: {calls:?}"
        );
        assert!(calls_of("spawn", &calls).is_empty(), "{failing}");
    }
}

#[test]
fn a_confirmed_broker_serves_the_whole_read_and_nothing_else_opens() {
    let (result, calls) = observe_ladder(all_attempts(), None, |attempt, trace| match attempt {
        ConnectAttempt::Broker(_) => served("broker", "pro", trace),
        _ => served("other", "wrong", trace),
    });
    assert_eq!(plan_of(&result.unwrap()), Some("pro"));
    assert_eq!(calls_of("broker", &calls), HANDSHAKE_AND_READS);
    assert!(calls_of("other", &calls).is_empty());
}

#[test]
fn an_unreachable_broker_falls_through_like_before() {
    let opened = RefCell::new(Vec::new());
    let result = observe_from_attempts(
        all_attempts(),
        |attempt, _| match attempt {
            ConnectAttempt::Broker(_) => {
                opened.borrow_mut().push("broker");
                Err(AppServerErr::Closed)
            }
            ConnectAttempt::DaemonWs(_) => {
                opened.borrow_mut().push("daemon");
                Ok(CannedTransport::new().with("account/rateLimits/read", plan_result("team")))
            }
            ConnectAttempt::Spawn => {
                opened.borrow_mut().push("spawn");
                Ok(CannedTransport::new())
            }
        },
        None,
        None,
        ts(),
        false,
    );
    assert_eq!(plan_of(&result.unwrap()), Some("team"));
    assert_eq!(*opened.borrow(), ["broker", "daemon"]);
}

#[test]
fn a_tolerated_failed_read_still_ends_the_ladder_at_the_first_attempt() {
    let (result, calls) = observe_ladder(all_attempts(), None, |attempt, trace| match attempt {
        ConnectAttempt::Broker(_) => {
            served("broker", "pro", trace).failing("account/rateLimits/read")
        }
        _ => served("other", "wrong", trace),
    });
    let observation = result.unwrap();
    assert_eq!(plan_of(&observation), None);
    assert!(observation.account_usage().is_none());
    assert_eq!(calls_of("broker", &calls), HANDSHAKE_AND_READS);
    assert!(calls_of("other", &calls).is_empty());
}

#[test]
fn transport_and_protocol_failures_fall_through_the_ladder() {
    type FaultFn = fn() -> AppServerErr;
    let transport_faults: [(&str, FaultFn); 2] = [
        ("timeout", || AppServerErr::Timeout),
        ("closed", || AppServerErr::Closed),
    ];
    for (fault_name, fault) in transport_faults {
        for method in [
            "account/rateLimits/read",
            "model/list",
            "thread/read",
            "thread/list",
        ] {
            let (result, calls) = observe_ladder(
                all_attempts(),
                Some("sess-1"),
                |attempt, trace| match attempt {
                    ConnectAttempt::Broker(_) => {
                        served("broker", "wrong", trace).faulting(method, fault)
                    }
                    ConnectAttempt::DaemonWs(_) => served("daemon", "team", trace),
                    ConnectAttempt::Spawn => served("spawn", "spawn", trace),
                },
            );
            assert_eq!(
                plan_of(&result.unwrap()),
                Some("team"),
                "{fault_name} on {method}"
            );
            assert!(
                calls_of("broker", &calls).ends_with(&[method.to_owned()]),
                "{fault_name} on {method}: {calls:?}"
            );
            assert!(calls_of("spawn", &calls).is_empty());
        }
    }

    // Protocol errors on authoritative rate limits still fall through the ladder.
    let protocol_fault: FaultFn = || AppServerErr::Protocol("bad wire".into());
    let (result, calls) =
        observe_ladder(
            all_attempts(),
            Some("sess-1"),
            |attempt, trace| match attempt {
                ConnectAttempt::Broker(_) => served("broker", "wrong", trace)
                    .faulting("account/rateLimits/read", protocol_fault),
                ConnectAttempt::DaemonWs(_) => served("daemon", "team", trace),
                ConnectAttempt::Spawn => served("spawn", "spawn", trace),
            },
        );
    assert_eq!(plan_of(&result.unwrap()), Some("team"));
    assert!(calls_of("broker", &calls).ends_with(&["account/rateLimits/read".to_owned()]));
    assert!(calls_of("spawn", &calls).is_empty());

    // Protocol errors (wire/schema drift) on optional model or thread reads degrade
    // only that optional field while keeping the warm attempt's rate limits, account,
    // and agent version without falling through.
    for (method, bad_body) in [
        ("model/list", json!({"data": "not-an-array"})),
        ("thread/read", json!("not-an-object")),
        ("thread/list", json!({"data": "not-an-array"})),
    ] {
        let (result, calls) = observe_ladder(all_attempts(), Some("sess-1"), |attempt, trace| {
            match attempt {
                ConnectAttempt::Broker(_) => {
                    let mut transport = served("broker", "pro", trace)
                        .with(
                            "thread/read",
                            json!({"thread": {"id": "sess-1", "name": "Warm title"}}),
                        )
                        .with(method, bad_body.clone());
                    if method == "thread/read" {
                        // Also keep thread/list empty so session_name degrades to None.
                        transport = transport.with("thread/list", json!({"data": []}));
                    } else if method == "thread/list" {
                        // Empty thread/read forces thread_summary to query thread/list.
                        transport = transport.with("thread/read", json!({}));
                    }
                    transport
                }
                ConnectAttempt::DaemonWs(_) => served("daemon", "wrong-daemon", trace),
                ConnectAttempt::Spawn => served("spawn", "wrong-spawn", trace),
            }
        });
        let obs = result.expect("optional protocol drift should stay on warm attempt");
        assert_eq!(plan_of(&obs), Some("pro"), "{method}");
        assert!(obs.context.rate_limits.is_some(), "{method}");
        assert_eq!(
            obs.context.agent_version.as_deref(),
            Some("0.135.0"),
            "{method}"
        );
        if method == "model/list" {
            assert_eq!(obs.context.model_display_name, None);
            assert_eq!(obs.context.session_name.as_deref(), Some("Warm title"));
        } else {
            assert_eq!(
                obs.context.model_display_name.as_deref(),
                Some("GPT-5.5 Codex")
            );
            assert_eq!(obs.context.session_name, None, "{method}");
        }
        assert!(calls_of("daemon", &calls).is_empty(), "{method}: {calls:?}");
        assert!(calls_of("spawn", &calls).is_empty(), "{method}: {calls:?}");
    }
}

#[test]
fn oauth_rate_limits_jsonrpc_failure_falls_through_and_preserves_prior_context() {
    let draining = || AppServerErr::JsonRpc {
        code: -32600,
        message: "draining".into(),
    };
    let (result, calls) =
        observe_ladder_with(all_attempts(), None, true, |attempt, trace| match attempt {
            ConnectAttempt::Broker(_) => {
                served("broker", "wrong", trace).faulting("account/rateLimits/read", draining)
            }
            ConnectAttempt::DaemonWs(_) => served("daemon", "team", trace),
            ConnectAttempt::Spawn => served("spawn", "spawn", trace),
        });
    assert_eq!(plan_of(&result.unwrap()), Some("team"));
    assert_eq!(calls_of("daemon", &calls), HANDSHAKE_AND_READS);

    let (all_failed, _) = observe_ladder_with(all_attempts(), None, true, |_, trace| {
        served("any", "wrong", trace).faulting("account/rateLimits/read", draining)
    });
    assert!(all_failed.is_err());
}

#[test]
fn unqueried_rate_limits_preserve_prior_windows_and_plan_while_updating_metadata() {
    let first_at = Timestamp::from_second(1_700_000_050).unwrap();
    let mut record = crate::agents::context::record::AgentContextRecord::new(
        "codex",
        "sess-1",
        AgentContext::new("codex", first_at),
    );
    merge_app_server_context(&mut record, &app_server_context(first_at));
    assert_eq!(
        record
            .context
            .rate_limits
            .as_ref()
            .and_then(|limits| limits.windows.first())
            .and_then(|window| window.used_percentage),
        Some(55)
    );
    assert_eq!(
        record
            .context
            .account
            .as_ref()
            .and_then(|account| account.plan.as_deref()),
        Some("pro")
    );

    // Keyring ChatGPT login (no auth.json -> expect_rate_limits = false) meets a
    // draining child returning -32600 on account/rateLimits/read.
    let draining = || AppServerErr::JsonRpc {
        code: -32600,
        message: "draining".into(),
    };
    let mut obs = observe_canned(
        CannedTransport::new()
            .with(
                "initialize",
                json!({"userAgent": "rimz/0.163.0 (Linux; x86_64)"}),
            )
            .faulting("account/rateLimits/read", draining)
            .with("model/list", model_list_result())
            .with(
                "thread/read",
                json!({"thread": {"id": "sess-1", "name": "Fresh title"}}),
            ),
        Some("sess-1"),
        Some("gpt-5.5-codex"),
    );
    obs.preserve_prior_rate_limits(Some(&record));
    assert!(
        obs.account_usage().is_none(),
        "unqueried rate limits must not publish stale realtime usage"
    );
    merge_app_server_context(&mut record, &obs.context);
    assert_eq!(
        record
            .context
            .rate_limits
            .as_ref()
            .and_then(|limits| limits.windows.first())
            .and_then(|window| window.used_percentage),
        Some(55)
    );
    assert_eq!(
        record
            .context
            .account
            .as_ref()
            .and_then(|account| account.plan.as_deref()),
        Some("pro")
    );
    assert_eq!(
        record.context.model_display_name.as_deref(),
        Some("GPT-5.5 Codex")
    );
    assert_eq!(record.context.session_name.as_deref(), Some("Fresh title"));
    assert_eq!(record.context.agent_version.as_deref(), Some("0.163.0"));

    // Contrast: a genuine Ok empty RateLimitsResponse (account_usage is Some)
    // clears rate_limits and account.
    let mut cleared = observe_canned(
        CannedTransport::new().with("account/rateLimits/read", json!({})),
        None,
        None,
    );
    cleared.preserve_prior_rate_limits(Some(&record));
    merge_app_server_context(&mut record, &cleared.context);
    assert_eq!(record.context.rate_limits, None);
    assert_eq!(record.context.account, None);
}

#[test]
fn mixed_auth_file_with_api_key_tolerates_rate_limits_error_without_cold_spawn() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("auth.json"),
        r#"{"OPENAI_API_KEY":"sk-123","tokens":{"access_token":"tok"}}"#,
    )
    .unwrap();
    let env = BTreeMap::from([("CODEX_HOME".to_owned(), dir.path().display().to_string())]);
    let expect_rate_limits = super::super::oauth_usage::has_oauth_credentials(&env);
    assert!(!expect_rate_limits);

    let draining = || AppServerErr::JsonRpc {
        code: -32600,
        message: "api key login has no rate limits".into(),
    };
    let (result, calls) = observe_ladder_with(
        all_attempts(),
        None,
        expect_rate_limits,
        |attempt, trace| match attempt {
            ConnectAttempt::Broker(_) => {
                served("broker", "unused", trace).faulting("account/rateLimits/read", draining)
            }
            ConnectAttempt::DaemonWs(_) => served("daemon", "wrong-daemon", trace),
            ConnectAttempt::Spawn => served("spawn", "wrong-spawn", trace),
        },
    );
    let obs = result.expect("mixed API-key auth.json should tolerate -32600 on first attempt");
    assert_eq!(
        obs.context.model_display_name.as_deref(),
        Some("GPT-5.5 Codex")
    );
    assert!(obs.account_usage().is_none());
    assert_eq!(calls_of("broker", &calls), HANDSHAKE_AND_READS);
    assert!(calls_of("daemon", &calls).is_empty());
    assert!(calls_of("spawn", &calls).is_empty());
}

#[test]
fn every_attempt_unconfirmed_reports_the_last_attempt() {
    let (result, _) = observe_ladder(all_attempts(), None, |attempt, trace| {
        served("any", "wrong", trace).unconfirmed(match attempt {
            ConnectAttempt::Spawn => "account/rateLimits/read",
            _ => "initialize",
        })
    });
    assert_eq!(
        result.err().unwrap().to_string(),
        "cold spawn: codex app-server broker did not confirm it serves the login"
    );
}

#[test]
fn an_unconfirmed_broker_falls_through_for_the_model_catalog_too() {
    let trace = Trace::default();
    let entries = catalog_from_attempts(
        attempts_for(Some(Path::new("broker")), None),
        Instant::now() + Duration::from_secs(2),
        |attempt, _| {
            Ok(match attempt {
                ConnectAttempt::Broker(_) => CannedTransport::new()
                    .unconfirmed("initialize")
                    .with("model/list", json!({"data": [{"id": "wrong"}]}))
                    .traced("broker", &trace),
                _ => CannedTransport::new()
                    .with("model/list", model_list_result())
                    .traced("spawn", &trace),
            })
        },
    )
    .unwrap();
    assert_eq!(entries[0].id, "gpt-5.5-codex");
    assert_eq!(
        *trace.borrow(),
        [
            "broker:initialize",
            "spawn:initialize",
            "spawn:notify:initialized",
            "spawn:model/list"
        ]
    );
}

#[test]
fn a_broker_attempt_without_a_resolvable_home_is_unconfirmed_before_connecting() {
    let result = Transport::open(
        &ConnectAttempt::Broker(PathBuf::from("/nonexistent/broker.sock")),
        Path::new("codex"),
        &BTreeMap::new(),
        None,
        Duration::from_secs(1),
    );
    assert!(matches!(result, Err(AppServerErr::Unconfirmed)));
}
