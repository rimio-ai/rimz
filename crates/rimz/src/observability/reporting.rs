use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use sentry::ClientInitGuard;
use sentry::protocol::Event;
use sentry::types::Dsn;
use sentry_tracing::{BreadcrumbLayer, ErrorLayer, SpanLayer};
use tracing::Level;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{LevelFilter, filter_fn};
use tracing_subscriber::registry::LookupSpan;

use super::{BREADCRUMB_TARGET, SIDEBAR_HEALTH_TARGET, ScopeFacts};
use crate::config::{MachineConfig, SentryConfig};
use crate::workspace::ENV_WORKSPACE_ID;

const ENV_DSN: &str = "RIMZ_SENTRY_DSN";
const ENV_ENVIRONMENT: &str = "RIMZ_SENTRY_ENVIRONMENT";

const AGENT_CONDITION_TARGET: &str = "rimz::agent::turn_error";

const RATE_LIMIT_WINDOW_MS: u64 = 60_000;
const RATE_LIMIT_BURST: u32 = 5;
const RATE_LIMIT_MAX_KEYS: usize = 1024;

#[must_use = "drop flushes pending events; hold the guard for the process lifetime"]
pub enum Reporting {
    Off,
    On(ClientInitGuard),
    InvalidDsn(String),
}

impl Reporting {
    pub fn enabled(&self) -> bool {
        matches!(self, Self::On(_))
    }

    pub fn report(&self) {
        if let Self::InvalidDsn(error) = self {
            tracing::error!(
                target: "rimz::observability",
                error = %error,
                "invalid Sentry DSN; reporting disabled — fix [sentry] dsn in ~/.rimz/config.toml or set RIMZ_SENTRY_DSN",
            );
        }
    }
}

pub fn init() -> Reporting {
    let config = SentryConfig::load_lenient(&MachineConfig::config_path());
    let Some((dsn, environment)) = resolve_from(
        env_nonempty(ENV_DSN),
        env_nonempty(ENV_ENVIRONMENT),
        &config,
    ) else {
        return Reporting::Off;
    };
    let dsn = match dsn.parse::<sentry::types::Dsn>() {
        Ok(dsn) => dsn,
        Err(err) => return Reporting::InvalidDsn(err.to_string()),
    };
    let guard = sentry::init(client_options(dsn, environment));
    tag_scope();
    Reporting::On(guard)
}

fn client_options(dsn: Dsn, environment: String) -> sentry::ClientOptions {
    let callback = before_send();
    let mut options = sentry::ClientOptions::new()
        .maybe_release(release())
        .environment(environment)
        .send_default_pii(false)
        .attach_stacktrace(true)
        .in_app_include(["rimz"])
        .in_app_exclude(["sentry", "tracing"])
        .before_send(move |event| callback(event));
    options.dsn = Some(dsn);
    options
}

fn release() -> Option<Cow<'static, str>> {
    match crate::build_id::current() {
        Some(build) => Some(Cow::Owned(format!("rimz@{build}"))),
        None => sentry::release_name!(),
    }
}

fn before_send() -> Arc<dyn Fn(Event<'static>) -> Option<Event<'static>> + Send + Sync> {
    let limiter = Arc::new(Mutex::new(RateLimiter::new()));
    let base = Instant::now();
    Arc::new(move |mut event: Event<'static>| {
        event.server_name = None;
        let Some(logger) = event.logger.clone() else {
            return Some(event);
        };
        event
            .tags
            .insert("fault".to_owned(), fault_for(&logger).to_owned());
        let parts = fingerprint_components(
            &logger,
            event.tags.get("operation").map(String::as_str),
            event.message.as_deref(),
        );
        let key = hash_parts(&parts);
        event.fingerprint = parts.into_iter().map(Cow::Owned).collect::<Vec<_>>().into();
        let now_ms = u64::try_from(base.elapsed().as_millis()).unwrap_or(u64::MAX);
        // Nothing panics while holding this lock, so it is never poisoned.
        if limiter
            .lock()
            .expect("sentry rate-limiter lock")
            .over_budget(key, now_ms)
        {
            return None;
        }
        Some(event)
    })
}

fn fault_for(logger: &str) -> &'static str {
    if logger == AGENT_CONDITION_TARGET {
        "agent"
    } else {
        "rimz"
    }
}

fn fingerprint_components(
    logger: &str,
    operation: Option<&str>,
    message: Option<&str>,
) -> Vec<String> {
    let mut parts = Vec::with_capacity(4);
    parts.push("rimz".to_owned());
    parts.push(logger.to_owned());
    if let Some(operation) = operation {
        parts.push(format!("op:{operation}"));
    }
    if let Some(message) = message {
        parts.push(format!("msg:{message}"));
    }
    parts
}

fn hash_parts(parts: &[String]) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for part in parts {
        part.hash(&mut hasher);
    }
    hasher.finish()
}

struct RateLimiter {
    windows: HashMap<u64, Window>,
    earliest_start_ms: u64,
}

struct Window {
    start_ms: u64,
    count: u32,
}

impl RateLimiter {
    fn new() -> Self {
        Self {
            windows: HashMap::new(),
            earliest_start_ms: u64::MAX,
        }
    }

    fn over_budget(&mut self, key: u64, now_ms: u64) -> bool {
        if let Some(window) = self.windows.get_mut(&key) {
            let mut rolled_earliest = false;
            if now_ms.saturating_sub(window.start_ms) >= RATE_LIMIT_WINDOW_MS {
                rolled_earliest = window.start_ms == self.earliest_start_ms;
                window.start_ms = now_ms;
                window.count = 0;
            }
            window.count += 1;
            let over = window.count > RATE_LIMIT_BURST;
            if rolled_earliest {
                self.recompute_earliest();
            }
            return over;
        }
        if self.windows.len() >= RATE_LIMIT_MAX_KEYS {
            if now_ms.saturating_sub(self.earliest_start_ms) < RATE_LIMIT_WINDOW_MS {
                return true;
            }
            self.windows
                .retain(|_, window| now_ms.saturating_sub(window.start_ms) < RATE_LIMIT_WINDOW_MS);
            self.recompute_earliest();
            if self.windows.len() >= RATE_LIMIT_MAX_KEYS {
                return true;
            }
        }
        self.earliest_start_ms = self.earliest_start_ms.min(now_ms);
        self.windows.insert(
            key,
            Window {
                start_ms: now_ms,
                count: 1,
            },
        );
        false
    }

    fn recompute_earliest(&mut self) {
        self.earliest_start_ms = self
            .windows
            .values()
            .map(|window| window.start_ms)
            .min()
            .unwrap_or(u64::MAX);
    }
}

fn tag_scope() {
    if let Some(workspace) = env_nonempty(ENV_WORKSPACE_ID) {
        sentry::configure_scope(|scope| scope.set_tag("workspace", workspace));
    }
}

pub fn set_command_scope(facts: ScopeFacts<'_>) {
    use sentry::protocol::{Context, Value};

    let build = crate::build_id::current_if_ready();
    sentry::configure_scope(|scope| {
        scope.set_tag("command", facts.command);
        if let Some(build) = build {
            scope.set_tag("build", build);
        }
        let mut ctx = std::collections::BTreeMap::<String, Value>::new();
        ctx.insert("command".into(), facts.command.into());
        if let Some(build) = build {
            ctx.insert("build".into(), build.into());
        }
        if let Some(session) = facts.session {
            ctx.insert("session".into(), session.into());
        }
        if let Some(agent) = facts.agent {
            ctx.insert("agent".into(), agent.into());
        }
        scope.set_context("rimz", Context::Other(ctx));
    });
}

pub fn sentry_tracing_layer<S>() -> impl Layer<S>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    SpanLayer::new()
        .and_then(BreadcrumbLayer::new().with_filter(filter_fn(|metadata| {
            classify(*metadata.level(), metadata.target()) == EventRoute::Breadcrumb
        })))
        .and_then(ErrorLayer::new().with_filter(filter_fn(|metadata| {
            classify(*metadata.level(), metadata.target()) == EventRoute::Event
        })))
        .with_filter(LevelFilter::INFO)
}

#[derive(Debug, PartialEq, Eq)]
enum EventRoute {
    Ignore,
    Event,
    Breadcrumb,
}

fn classify(level: Level, target: &str) -> EventRoute {
    match level {
        Level::ERROR | Level::WARN if target == SIDEBAR_HEALTH_TARGET => EventRoute::Ignore,
        Level::ERROR | Level::WARN => EventRoute::Event,
        Level::INFO if target == BREADCRUMB_TARGET => EventRoute::Breadcrumb,
        _ => EventRoute::Ignore,
    }
}

fn env_nonempty(key: &str) -> Option<String> {
    crate::utils::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
}

fn resolve_from(
    env_dsn: Option<String>,
    env_environment: Option<String>,
    config: &SentryConfig,
) -> Option<(String, String)> {
    let dsn = env_dsn
        .or_else(|| config.dsn.clone())
        .filter(|value| !value.is_empty())?;
    let environment = env_environment
        .or_else(|| config.environment.clone())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default_environment().to_owned());
    Some((dsn, environment))
}

fn default_environment() -> &'static str {
    environment_for_build_profile(option_env!("RIMZ_BUILD_PROFILE"))
}

fn environment_for_build_profile(profile: Option<&str>) -> &'static str {
    if profile == Some("release") {
        "production"
    } else {
        "development"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with(dsn: Option<&str>, environment: Option<&str>) -> SentryConfig {
        SentryConfig {
            dsn: dsn.map(ToOwned::to_owned),
            environment: environment.map(ToOwned::to_owned),
        }
    }

    #[test]
    fn core_file_sentry_read_preserves_whole_file_leniency() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let sentry = "[sentry]\ndsn = 'https://k@o1.ingest.sentry.io/2'\nenvironment = 'staging'\n";
        let expected = config_with(Some("https://k@o1.ingest.sentry.io/2"), Some("staging"));
        let cases = [
            (sentry.to_owned(), expected.clone()),
            ("timezone = 'UTC'\n".to_owned(), SentryConfig::default()),
            (
                format!("{sentry}[mux]\ndefault = 'invalid'\n"),
                SentryConfig::default(),
            ),
            (
                format!("{sentry}[agents.profiles.retired]\n"),
                SentryConfig::default(),
            ),
            (format!("{sentry}broken = [\n"), SentryConfig::default()),
        ];
        let actual = cases
            .iter()
            .map(|(text, _)| {
                std::fs::write(&path, text).unwrap();
                SentryConfig::load_lenient(&path)
            })
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            cases
                .into_iter()
                .map(|(_, config)| config)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn unset_dsn_resolves_to_none() {
        assert!(resolve_from(None, None, &SentryConfig::default()).is_none());
        assert!(resolve_from(None, None, &config_with(Some(""), None)).is_none());
    }

    #[test]
    fn config_dsn_defaults_environment_by_build_profile() {
        let (dsn, environment) = resolve_from(
            None,
            None,
            &config_with(Some("https://k@o1.ingest.sentry.io/2"), None),
        )
        .expect("dsn resolves");
        assert_eq!(dsn, "https://k@o1.ingest.sentry.io/2");
        assert_eq!(environment, default_environment());
        assert_eq!(environment, "development");
    }

    #[test]
    fn build_profile_maps_release_only_to_production() {
        assert_eq!(environment_for_build_profile(Some("release")), "production");
        assert_eq!(
            environment_for_build_profile(Some("profiling")),
            "development"
        );
        assert_eq!(environment_for_build_profile(Some("debug")), "development");
        assert_eq!(environment_for_build_profile(None), "development");
    }

    #[test]
    fn env_overrides_config_dsn_and_environment() {
        let config = config_with(Some("https://config@o1.ingest.sentry.io/2"), Some("prod"));
        let (dsn, environment) = resolve_from(
            Some("https://env@o9.ingest.sentry.io/9".to_owned()),
            Some("dev".to_owned()),
            &config,
        )
        .expect("dsn resolves");
        assert_eq!(dsn, "https://env@o9.ingest.sentry.io/9");
        assert_eq!(environment, "dev");
    }

    #[test]
    fn config_environment_used_when_env_absent() {
        let config = config_with(Some("https://k@o1.ingest.sentry.io/2"), Some("staging"));
        let (_, environment) = resolve_from(None, None, &config).expect("dsn resolves");
        assert_eq!(environment, "staging");
    }

    #[test]
    fn classify_maps_levels_and_gates_breadcrumbs_to_the_trail_target() {
        assert_eq!(classify(Level::ERROR, "rimz::anything"), EventRoute::Event);
        assert_eq!(classify(Level::WARN, "rimz::anything"), EventRoute::Event);
        assert_eq!(
            classify(Level::ERROR, SIDEBAR_HEALTH_TARGET),
            EventRoute::Ignore
        );
        assert_eq!(
            classify(Level::WARN, SIDEBAR_HEALTH_TARGET),
            EventRoute::Ignore
        );
        assert_eq!(
            classify(Level::INFO, BREADCRUMB_TARGET),
            EventRoute::Breadcrumb
        );
        assert_eq!(
            classify(Level::INFO, "rimz::agents::runtime_control"),
            EventRoute::Ignore,
        );
        assert_eq!(
            classify(Level::DEBUG, BREADCRUMB_TARGET),
            EventRoute::Ignore
        );
        assert_eq!(classify(Level::TRACE, "rimz::anything"), EventRoute::Ignore);
    }

    #[test]
    fn release_is_build_id_qualified() {
        let release = release().expect("the test binary is digestible");
        assert!(release.starts_with("rimz@"), "release was {release:?}");
        assert_eq!(release.strip_prefix("rimz@"), crate::build_id::current());
    }

    #[test]
    fn fault_for_splits_agent_conditions_from_rimz() {
        assert_eq!(fault_for(AGENT_CONDITION_TARGET), "agent");
        assert_eq!(fault_for("rimz::agent::lifecycle"), "rimz");
        assert_eq!(fault_for("rimz::observability"), "rimz");
    }

    #[test]
    fn fingerprint_collapses_a_callsite_across_stacks() {
        let with_op =
            fingerprint_components("rimz::agent::lifecycle", Some("codex.spawn"), Some("boom"));
        assert_eq!(
            with_op,
            vec![
                "rimz".to_owned(),
                "rimz::agent::lifecycle".to_owned(),
                "op:codex.spawn".to_owned(),
                "msg:boom".to_owned(),
            ],
        );
        assert_eq!(
            with_op,
            fingerprint_components("rimz::agent::lifecycle", Some("codex.spawn"), Some("boom")),
        );
        assert_ne!(
            with_op,
            fingerprint_components("rimz::agent::lifecycle", Some("codex.spawn"), Some("other")),
        );
        assert_eq!(
            fingerprint_components("rimz::x", None, Some("m")),
            vec!["rimz".to_owned(), "rimz::x".to_owned(), "msg:m".to_owned()],
        );
    }

    #[test]
    fn rate_limiter_caps_a_hot_key_then_reopens_next_window() {
        let mut limiter = RateLimiter::new();
        let key = 7;
        for i in 0..RATE_LIMIT_BURST {
            assert!(
                !limiter.over_budget(key, 0),
                "event {i} within the burst passes"
            );
        }
        assert!(
            limiter.over_budget(key, 10),
            "burst+1 in the same window drops"
        );
        assert!(
            limiter.over_budget(key, RATE_LIMIT_WINDOW_MS - 1),
            "still dropping until the window closes",
        );
        assert!(
            !limiter.over_budget(key, RATE_LIMIT_WINDOW_MS),
            "the next window passes again",
        );
        assert!(
            !limiter.over_budget(99, RATE_LIMIT_WINDOW_MS),
            "an independent key has an independent budget",
        );
    }

    #[test]
    fn rate_limiter_bounds_tracked_keys_and_reopens_after_expiry() {
        let mut limiter = RateLimiter::new();
        for key in 0..RATE_LIMIT_MAX_KEYS as u64 {
            assert!(
                !limiter.over_budget(key, 0),
                "key {key} within key cap passes"
            );
        }
        assert_eq!(limiter.windows.len(), RATE_LIMIT_MAX_KEYS);

        for key in RATE_LIMIT_MAX_KEYS as u64..5_000 {
            assert!(
                limiter.over_budget(key, 1_000),
                "unseen key {key} past live key cap must drop"
            );
            assert!(
                limiter.windows.len() <= RATE_LIMIT_MAX_KEYS,
                "tracked keys must not exceed {RATE_LIMIT_MAX_KEYS}"
            );
        }

        for i in 1..RATE_LIMIT_BURST {
            assert!(
                !limiter.over_budget(0, 1_000),
                "already-tracked key still gets event {i} of its burst"
            );
        }
        assert!(
            limiter.over_budget(0, 1_000),
            "already-tracked key still enforces burst limit while saturated"
        );

        assert!(
            !limiter.over_budget(9_999, RATE_LIMIT_WINDOW_MS),
            "expired windows prune and admit new keys again"
        );
        assert_eq!(limiter.windows.len(), 1);

        let mut staggered = RateLimiter::new();
        assert!(!staggered.over_budget(0, 0));
        for key in 1..RATE_LIMIT_MAX_KEYS as u64 {
            assert!(!staggered.over_budget(key, 10_000));
        }
        assert!(
            staggered.over_budget(10_000, RATE_LIMIT_WINDOW_MS - 1),
            "no window has expired yet"
        );
        assert!(
            !staggered.over_budget(10_000, RATE_LIMIT_WINDOW_MS),
            "oldest window expired so one slot reopened"
        );
        assert_eq!(staggered.windows.len(), RATE_LIMIT_MAX_KEYS);
        assert!(
            staggered.over_budget(10_001, RATE_LIMIT_WINDOW_MS),
            "remaining keys at 10_000..=60_000 keep the table full"
        );
    }

    #[test]
    fn before_send_strips_server_name_and_leaves_non_reporting_events_unthrottled() {
        let hook = before_send();

        let mut reporting_event = Event::new();
        reporting_event.server_name = Some("dev-box.local".into());
        reporting_event.logger = Some("rimz::agent::lifecycle".to_owned());
        reporting_event.message = Some("boom".to_owned());
        let reporting_sent = hook(reporting_event).expect("first reporting event passes");
        assert!(reporting_sent.server_name.is_none());

        for i in 0..(RATE_LIMIT_BURST + 3) {
            let mut non_reporting = Event::new();
            non_reporting.server_name = Some("dev-box.local".into());
            non_reporting.message = Some("panic".to_owned());
            let default_fingerprint = non_reporting.fingerprint.clone();
            let sent = hook(non_reporting)
                .unwrap_or_else(|| panic!("non-reporting event {i} must not be throttled"));
            assert!(sent.server_name.is_none());
            assert!(!sent.tags.contains_key("fault"));
            assert_eq!(sent.fingerprint, default_fingerprint);
        }
    }

    #[test]
    fn sentry_tracing_layer_caps_max_level_hint_at_info() {
        use tracing::Subscriber;
        use tracing_subscriber::Registry;
        use tracing_subscriber::filter::EnvFilter;

        assert_eq!(
            Layer::<Registry>::max_level_hint(&sentry_tracing_layer::<Registry>()),
            Some(LevelFilter::INFO),
        );
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_filter(EnvFilter::new("warn")))
            .with(sentry_tracing_layer());
        assert_eq!(subscriber.max_level_hint(), Some(LevelFilter::INFO));
    }

    use std::time::Duration;

    use tracing_subscriber::layer::SubscriberExt;

    struct Recorder {
        events: Arc<Mutex<Vec<sentry::protocol::Event<'static>>>>,
    }

    impl sentry::Transport for Recorder {
        fn send_envelope(&self, envelope: sentry::Envelope) {
            for item in envelope.items() {
                if let sentry::protocol::EnvelopeItem::Event(event) = item {
                    self.events
                        .lock()
                        .expect("recorder lock")
                        .push(*event.clone());
                }
            }
        }
    }

    #[test]
    fn warn_and_error_route_to_sentry_at_matching_levels() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorder: Arc<Recorder> = Arc::new(Recorder {
            events: events.clone(),
        });
        let _guard = sentry::init(
            sentry::ClientOptions::new()
                .dsn("https://public@example.com/1")
                .transport(recorder),
        );

        let subscriber = tracing_subscriber::registry().with(sentry_tracing_layer());
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: BREADCRUMB_TARGET, "about to end the turn");
            tracing::warn!(
                target: "rimz::agent::turn_error",
                class = "PausedRateLimit",
                "agent turn ended on a provider error",
            );
            tracing::error!("a rimz failure");
        });
        sentry::Hub::current()
            .client()
            .expect("client installed")
            .flush(Some(Duration::from_secs(1)));

        let captured = events.lock().expect("recorder lock");
        let levels: Vec<sentry::Level> = captured.iter().map(|event| event.level).collect();
        assert_eq!(
            levels,
            vec![sentry::Level::Warning, sentry::Level::Error],
            "agent warning then rimz error, info is a breadcrumb not an event",
        );
        let warning = &captured[0];
        assert!(
            warning
                .breadcrumbs
                .values
                .iter()
                .any(|crumb| crumb.message.as_deref() == Some("about to end the turn")),
            "the info line rode along on the warning as a breadcrumb",
        );
    }

    #[test]
    fn enriched_scope_and_fields_reach_sentry() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorder: Arc<Recorder> = Arc::new(Recorder {
            events: events.clone(),
        });
        let _guard = sentry::init(
            sentry::ClientOptions::new()
                .dsn("https://public@example.com/1")
                .transport(recorder)
                .attach_stacktrace(true),
        );

        set_command_scope(ScopeFacts {
            command: "agents refresh-context",
            session: Some("ses_x"),
            agent: Some("codex"),
        });

        let subscriber = tracing_subscriber::registry().with(sentry_tracing_layer());
        tracing::subscriber::with_default(subscriber, || {
            let err = std::io::Error::other("boom");
            tracing::warn!(
                tags.operation = "oauth_usage",
                tags.provider = "codex",
                error = &err as &dyn std::error::Error,
                "OAuth account usage fetch failed",
            );
        });
        sentry::Hub::current()
            .client()
            .expect("client installed")
            .flush(Some(Duration::from_secs(1)));

        let captured = events.lock().expect("recorder lock");
        let event = captured
            .iter()
            .find(|event| event.level == sentry::Level::Warning)
            .expect("warning captured");
        assert_eq!(
            event.tags.get("command").map(String::as_str),
            Some("agents refresh-context")
        );
        assert_eq!(
            event.tags.get("operation").map(String::as_str),
            Some("oauth_usage")
        );
        assert_eq!(
            event.tags.get("provider").map(String::as_str),
            Some("codex")
        );
        assert!(
            !event.exception.values.is_empty(),
            "dyn Error attaches an exception"
        );
        match event.contexts.get("rimz") {
            Some(sentry::protocol::Context::Other(map)) => {
                assert_eq!(
                    map.get("session").and_then(|value| value.as_str()),
                    Some("ses_x")
                );
                assert_eq!(
                    map.get("agent").and_then(|value| value.as_str()),
                    Some("codex")
                );
            }
            other => panic!("missing or unexpected rimz context: {other:?}"),
        }
    }

    #[test]
    fn before_send_tags_fault_fingerprints_and_rate_limits() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorder: Arc<Recorder> = Arc::new(Recorder {
            events: events.clone(),
        });
        let options = client_options(
            "https://public@example.com/1"
                .parse()
                .expect("test dsn parses"),
            "test".to_owned(),
        )
        .transport(recorder);
        let _guard = sentry::init(options);

        let subscriber = tracing_subscriber::registry().with(sentry_tracing_layer());
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(
                target: AGENT_CONDITION_TARGET,
                class = "PausedRateLimit",
                "agent paused on a provider error",
            );
            for _ in 0..(RATE_LIMIT_BURST + 3) {
                tracing::warn!(
                    target: "rimz::agent::lifecycle",
                    "subagent names a parent with no row",
                );
            }
        });
        sentry::Hub::current()
            .client()
            .expect("client installed")
            .flush(Some(Duration::from_secs(1)));

        let captured = events.lock().expect("recorder lock");
        let agent = captured
            .iter()
            .find(|event| event.logger.as_deref() == Some(AGENT_CONDITION_TARGET))
            .expect("agent condition captured");
        assert_eq!(agent.tags.get("fault").map(String::as_str), Some("agent"));

        let rimz: Vec<_> = captured
            .iter()
            .filter(|event| event.logger.as_deref() == Some("rimz::agent::lifecycle"))
            .collect();
        assert_eq!(
            rimz.len(),
            RATE_LIMIT_BURST as usize,
            "the over-budget repeats were dropped before send",
        );
        assert!(
            rimz.iter()
                .all(|event| event.tags.get("fault").map(String::as_str) == Some("rimz")),
            "RimZ faults are tagged fault=rimz",
        );
        assert!(
            rimz.iter().all(|event| event
                .fingerprint
                .iter()
                .any(|part| part.as_ref() == "rimz::agent::lifecycle")),
            "the callsite is pinned to a stable fingerprint",
        );
    }
}
