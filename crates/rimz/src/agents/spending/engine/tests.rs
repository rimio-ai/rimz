use crate::RuntimePaths;
use crate::agents::spending::service::SpendingServiceRequest;
use crate::agents::spending::{
    CachedEntry, FileCacheEntry, HeadlineSpec, PROVIDER_SPENDING_VERSION, ProviderSpendingCache,
    SPENDING_STALE_GRACE, SPENDING_TTL, SpendCursor, SpendProgress, SpendScope, SpendWindowMode,
    Spending, SpendingDiskCache, SpendingWalker, WalkObserver as _, WalkRequest,
    override_discovered_spending_files_for_test, read_provider_spending_cache, read_spending_cache,
    read_workspace_spending_cache, unix_secs_now, utc_date, write_provider_spending_cache,
    write_spending_cache, write_workspace_spending_cache,
};
use crate::disk::single_flight::{Coalesced, coalesce};
use crate::ids::WorkspaceId;
use crate::utils::time::unix_now_ms;

use jiff::Timestamp;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

#[test]
fn provider_freshness_expires_at_local_midnight_inside_ttl() {
    let midnight = "2026-06-01T16:00:00Z"
        .parse::<Timestamp>()
        .unwrap()
        .as_millisecond() as u64;
    let cache = ProviderSpendingCache {
        version: PROVIDER_SPENDING_VERSION,
        refreshed_at_ms: midnight - 1,
        day_cutoff_secs: midnight / 1000 - 86_400,
        month_cutoff_secs: super::super::utc_month_start_secs(midnight / 1000).unwrap(),
        timezone: "Asia/Shanghai".into(),
        chart: crate::agents::spending::ChartSpend {
            today: super::super::local_day_index(midnight / 1000 - 1, Some("Asia/Shanghai"))
                .unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(cache.is_fresh_within(midnight - 1, SPENDING_TTL));
    assert!(!cache.is_fresh_within(midnight, SPENDING_TTL));
    let current = ProviderSpendingCache {
        refreshed_at_ms: midnight,
        day_cutoff_secs: midnight / 1000,
        chart: crate::agents::spending::ChartSpend {
            today: cache.chart.today + 1,
            ..Default::default()
        },
        ..cache.clone()
    };
    assert!(current.is_fresh_within(midnight, SPENDING_TTL));
    assert!(!current.is_fresh_within(midnight + SPENDING_TTL.as_millis() as u64 + 1, SPENDING_TTL));
    let straddled = ProviderSpendingCache {
        refreshed_at_ms: midnight,
        ..cache
    };
    assert!(
        !straddled.is_fresh_within(midnight, SPENDING_TTL),
        "a walk ending after midnight still carries the previous day's windows"
    );
}

#[test]
fn provider_freshness_uses_the_published_history_day_across_zones() {
    let now_ms = "2026-06-01T12:00:00Z"
        .parse::<Timestamp>()
        .unwrap()
        .as_millisecond() as u64;
    let mut cache = ProviderSpendingCache {
        version: PROVIDER_SPENDING_VERSION,
        refreshed_at_ms: now_ms,
        day_cutoff_secs: super::super::local_day_start_secs(now_ms / 1000, Some("Asia/Shanghai"))
            .unwrap(),
        month_cutoff_secs: super::super::utc_month_start_secs(now_ms / 1000).unwrap(),
        timezone: "UTC".into(),
        chart: crate::agents::spending::ChartSpend {
            today: super::super::local_day_index(now_ms / 1000, Some("UTC")).unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(cache.is_fresh_within(now_ms, SPENDING_TTL));
    assert!(cache.is_fresh_within(now_ms, SPENDING_STALE_GRACE));
    cache.chart.today -= 1;
    assert!(!cache.is_fresh_within(now_ms, SPENDING_TTL));
    assert!(!cache.is_fresh_within(now_ms, SPENDING_STALE_GRACE));
}

fn published_workspace_fixture() -> (tempfile::TempDir, RuntimePaths) {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().unwrap();
    assert!(write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &ProviderSpendingCache::default(),
    ));
    (dir, runtime)
}

fn effort_fixture() -> (tempfile::TempDir, RuntimePaths, u64) {
    use crate::agents::spending::{session_effort, session_roles};
    let (dir, runtime) = published_workspace_fixture();
    let at = Timestamp::from_second(1_750_000_000).unwrap();
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    session_roles::record(
        &runtime,
        &session_roles::SessionRoleRecord {
            kind: kind.clone(),
            session: "effort-only".into(),
            at,
            role: session_roles::SessionRole::Subagent {
                profile: "fast".into(),
                owner: None,
            },
        },
    )
    .unwrap();
    let record = session_effort::SessionEffortRecord {
        kind,
        session: "effort-only".into(),
        at,
        event: session_effort::SessionEffortEvent::Active { active_ms: 1234 },
    };
    let path = runtime.shared_session_effort(at.to_zoned_datetime(jiff::tz::TimeZone::UTC).date());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
    (dir, runtime, at.as_second() as u64)
}

#[test]
fn walker_includes_effort_without_any_transcript_files() {
    let (_dir, runtime, now_secs) = effort_fixture();
    let result = SpendingWalker::new().walk_local(
        &runtime.shared_spending_cursor_path(),
        &crate::agents::spending::WalkRequest {
            history: &runtime.spending_history,
            files: &[],
            prices: &Default::default(),
            now_secs,
            origin_overrides: &Default::default(),
            user_inputs: &[],
            scope: None,
            spec: &HeadlineSpec::default(),
        },
        &mut crate::agents::spending::SilentWalk,
    );
    let roles = serde_json::to_value(result.roles).unwrap();
    assert_eq!(
        roles["subagents"]["fast"]["effort"]["year"]["active_ms"],
        1234
    );
}

#[test]
fn checkpoint_publication_includes_effort_without_spend() {
    let (_dir, runtime, now_secs) = effort_fixture();
    let request = service_request(&runtime, None, &HeadlineSpec::default());
    publish_checkpoint(
        &runtime,
        &request,
        &[],
        Vec::new(),
        now_secs,
        &Default::default(),
    );
    let roles = serde_json::to_value(
        read_provider_spending_cache(&runtime.shared_provider_spending_path()).roles,
    )
    .unwrap();
    assert_eq!(
        roles["subagents"]["fast"]["effort"]["year"]["active_ms"],
        1234
    );
}

#[test]
fn empty_fleet_publication_includes_effort_and_maintains_old_segments() {
    use crate::agents::spending::session_effort::{
        SessionEffortEvent, SessionEffortRecord, read_segment,
    };
    let (_dir, runtime, now_secs) = effort_fixture();
    let old = Timestamp::from_second(now_secs as i64 - 10 * 86_400).unwrap();
    let old_path =
        runtime.shared_session_effort(old.to_zoned_datetime(jiff::tz::TimeZone::UTC).date());
    let record = SessionEffortRecord {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        session: "effort-only".into(),
        at: old,
        event: SessionEffortEvent::FromUser,
    };
    std::fs::write(
        &old_path,
        format!("{}\n", serde_json::to_string(&record).unwrap()),
    )
    .unwrap();
    let request = service_request(&runtime, None, &HeadlineSpec::default());
    let context = super::RequestContext::new(&runtime, &request);
    let result = super::walk_fleet_spending_files(
        &mut SpendingWalker::new(),
        &context,
        super::FleetWalk::Publish,
        &mut |_| {},
        std::sync::Arc::from([]),
        now_secs,
    );
    let roles = serde_json::to_value(&result.provider.roles).unwrap();
    assert_eq!(
        roles["subagents"]["fast"]["effort"]["year"]["active_ms"],
        1234
    );
    assert!(
        matches!(
            read_segment(&old_path)[0].event,
            SessionEffortEvent::Totals { from_user: 1, .. }
        ),
        "the producer must maintain effort segments even with no spend files"
    );
}

fn one_recorded_two_dollar_day_without_transcripts()
-> (tempfile::TempDir, RuntimePaths, SpendingWalker, u64) {
    use crate::agents::ProviderLogin;
    use crate::ids::AgentKind;
    let (dir, runtime, now_secs) = effort_fixture();
    let home = runtime
        .shared_spending_cursor_path()
        .parent()
        .unwrap()
        .join("claude");
    std::fs::create_dir_all(home.join("projects")).unwrap();
    let mut walker = SpendingWalker::new();
    walker.discovery.discover(
        std::iter::once((
            ProviderLogin::default_for(AgentKind::new_unchecked("claude")),
            crate::agents::definition_by_kind("claude").unwrap(),
            BTreeMap::from([(
                "CLAUDE_CONFIG_DIR".into(),
                home.to_string_lossy().into_owned(),
            )]),
        )),
        now_secs,
    );
    let at = Timestamp::from_second(now_secs as i64 - 20 * 86_400).unwrap();
    let path = runtime
        .spending_history
        .spend(at.to_zoned_datetime(jiff::tz::TimeZone::UTC).year());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::json!({
            "kind": "claude", "account": home, "day": at.to_zoned_datetime(jiff::tz::TimeZone::UTC).date(),
            "rows": [{"session": {"native": "effort-only"}, "ts": at.as_second(), "usd": 2.0}]
        })
        .to_string(),
    )
    .unwrap();
    (dir, runtime, walker, now_secs)
}

#[test]
fn empty_fleet_and_checkpoint_publications_include_closed_days() {
    let (_dir, runtime, mut walker, now_secs) = one_recorded_two_dollar_day_without_transcripts();
    let request = service_request(&runtime, None, &HeadlineSpec::default());
    let context = super::RequestContext::new(&runtime, &request);
    let result = super::walk_fleet_spending_files(
        &mut walker,
        &context,
        super::FleetWalk::Publish,
        &mut |_| {},
        std::sync::Arc::from([]),
        now_secs,
    );
    assert_eq!(result.provider.spending.total.month.usd, 2.0);
    assert_eq!(result.provider.roles.subagents["fast"].tally.month.usd, 2.0);
    let provider_path = runtime.shared_provider_spending_path();
    write_provider_spending_cache(&provider_path, &ProviderSpendingCache::default());
    publish_checkpoint(
        &runtime,
        &request,
        &[],
        walker.discovery.history_accounts.clone(),
        now_secs,
        &Default::default(),
    );
    assert_eq!(
        read_provider_spending_cache(&provider_path)
            .spending
            .total
            .month
            .usd,
        2.0
    );
}

#[test]
fn authoritative_empty_fleet_replaces_a_nonzero_prior_publication() {
    let (_dir, runtime, mut walker, now_secs) = one_recorded_two_dollar_day_without_transcripts();
    let provider_path = runtime.shared_provider_spending_path();
    let mut prior = ProviderSpendingCache {
        refreshed_at_ms: 1,
        ..Default::default()
    };
    prior.spending.total.year.usd = 981.0;
    prior.spending.total.month.usd = 981.0;
    write_provider_spending_cache(&provider_path, &prior);
    let request = service_request(&runtime, None, &HeadlineSpec::default());
    let result = super::walk_fleet_spending_files(
        &mut walker,
        &super::RequestContext::new(&runtime, &request),
        super::FleetWalk::Publish,
        &mut |_| {},
        std::sync::Arc::from([]),
        now_secs,
    );
    assert_eq!(result.provider.spending.total.month.usd, 2.0);
    let published = read_provider_spending_cache(&provider_path);
    assert_eq!(published.spending.total.month.usd, 2.0);
    assert_eq!(published.refreshed_at_ms, result.provider.refreshed_at_ms);
}

#[test]
fn unscoped_walks_return_a_bare_stamped_workspace_cache() {
    let bare = |caches: &crate::agents::spending::SpendingCaches| {
        crate::agents::spending::WorkspaceSpendingCache {
            version: crate::agents::spending::WORKSPACE_SPENDING_VERSION,
            refreshed_at_ms: caches.provider.refreshed_at_ms,
            ..Default::default()
        }
    };
    let (_dir, runtime, now_secs) = effort_fixture();
    let request = service_request(&runtime, None, &HeadlineSpec::default());
    let empty = super::walk_fleet_spending_files(
        &mut SpendingWalker::new(),
        &super::RequestContext::new(&runtime, &request),
        super::FleetWalk::Publish,
        &mut |_| {},
        std::sync::Arc::from([]),
        now_secs,
    );
    assert_eq!(empty.workspace, bare(&empty));
    assert!(runtime.workspace_spending_files().is_empty());

    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let transcript = dir.path().join("claude.jsonl");
    let now_secs = unix_secs_now();
    std::fs::write(
        &transcript,
        claude_cost_line_in(now_secs, 2.5, "bare", &dir.path().join("repo")),
    )
    .expect("transcript");
    let _discovered = override_discovered_spending_files_for_test(vec![default_login_file(
        "claude",
        &transcript,
    )]);
    let walked = walk_fleet_spending(
        &mut SpendingWalker::new(),
        &runtime,
        None,
        &HeadlineSpec::default(),
        false,
    );
    assert!((walked.provider.spending.total.year.usd - 2.5).abs() < 1e-9);
    assert_eq!(walked.workspace, bare(&walked));
}

#[test]
fn empty_fleet_still_publishes_when_shared_maintenance_is_unavailable() {
    use crate::agents::spending::session_effort::{SessionEffortEvent, SessionEffortRecord};
    use crate::disk::lock::WorkspaceLock;

    for mark in [None, Some("2\n"), Some("invalid\n")] {
        let (_dir, runtime, now_secs) = effort_fixture();
        let paths = &runtime.spending_history;
        std::fs::create_dir_all(&paths.history_root).unwrap();
        let hold = if let Some(mark) = mark {
            std::fs::write(paths.format(), mark).unwrap();
            None
        } else {
            WorkspaceLock::try_acquire_mode(&paths.maintain_lock(), 0o664).unwrap()
        };
        let old = Timestamp::from_second(now_secs as i64 - 10 * 86_400).unwrap();
        let old_path =
            runtime.shared_session_effort(old.to_zoned_datetime(jiff::tz::TimeZone::UTC).date());
        let record = SessionEffortRecord {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            session: "effort-only".into(),
            at: old,
            event: SessionEffortEvent::FromUser,
        };
        let bytes = serde_json::to_vec(&record).unwrap();
        std::fs::write(&old_path, &bytes).unwrap();
        let request = service_request(&runtime, None, &HeadlineSpec::default());
        let context = super::RequestContext::new(&runtime, &request);
        let result = super::walk_fleet_spending_files(
            &mut SpendingWalker::new(),
            &context,
            super::FleetWalk::Publish,
            &mut |_| {},
            std::sync::Arc::from([]),
            now_secs,
        );
        assert_eq!(
            std::fs::read(&old_path).unwrap(),
            bytes,
            "busy or newer stores must not compact"
        );
        let published = read_provider_spending_cache(&runtime.shared_provider_spending_path());
        assert!(
            published.refreshed_at_ms > 0,
            "skipping maintenance must not skip publication"
        );
        assert_eq!(published.refreshed_at_ms, result.provider.refreshed_at_ms);
        drop(hold);
    }
}

fn publish_workspace(runtime: &RuntimePaths, scope_hash: &str, usd: f64) {
    let mut cache = crate::agents::spending::WorkspaceSpendingCache {
        scope_hash: scope_hash.to_owned(),
        ..Default::default()
    };
    cache.tally.year.usd = usd;
    write_workspace_spending_cache(&runtime.workspace_spending_path(scope_hash), &cache);
}

#[test]
fn current_publication_serves_sole_mismatched_sidecar() {
    let (dir, runtime) = published_workspace_fixture();
    publish_workspace(&runtime, &"a".repeat(64), 12.5);
    let request = service_request(&runtime, Some(dir.path()), &HeadlineSpec::default());

    let served = super::current_publication(&runtime, &request).unwrap();

    assert_eq!(served.workspace.tally.year.usd, 12.5);
}

#[test]
fn current_publication_leaves_unscoped_requests_without_workspace_tally() {
    let (_dir, runtime) = published_workspace_fixture();
    publish_workspace(&runtime, &"a".repeat(64), 12.5);

    let global = SpendingServiceRequest::global(HeadlineSpec::default());
    let served_global = super::current_publication(&runtime, &global).unwrap();
    assert_eq!(
        served_global.workspace,
        Default::default(),
        "a global request must not inherit an unrelated workspace sidecar"
    );

    let empty_scope = service_request(&runtime, None, &HeadlineSpec::default());
    let served_empty = super::current_publication(&runtime, &empty_scope).unwrap();
    assert_eq!(
        served_empty.workspace,
        Default::default(),
        "an empty-scope workspace request must not inherit an unrelated workspace sidecar"
    );
}

#[test]
fn current_publication_defaults_for_two_mismatched_sidecars() {
    let (dir, runtime) = published_workspace_fixture();
    publish_workspace(&runtime, &"a".repeat(64), 12.5);
    publish_workspace(&runtime, &"b".repeat(64), 25.0);
    let request = service_request(&runtime, Some(dir.path()), &HeadlineSpec::default());

    let served = super::current_publication(&runtime, &request).unwrap();

    assert_eq!(served.workspace, Default::default());
}

#[test]
fn current_publication_prefers_exact_sidecar() {
    let (dir, runtime) = published_workspace_fixture();
    let scope = SpendScope::for_workspace(Some(dir.path()), &[], None);
    publish_workspace(&runtime, &"a".repeat(64), 12.5);
    publish_workspace(&runtime, &scope.hash(), 25.0);
    let request = service_request(&runtime, Some(dir.path()), &HeadlineSpec::default());

    let served = super::current_publication(&runtime, &request).unwrap();

    assert_eq!(served.workspace.tally.year.usd, 25.0);
    assert_eq!(served.workspace.scope_hash, scope.hash());
}

#[test]
fn failed_workspace_write_keeps_the_prior_scope_publication() {
    let (dir, runtime) = published_workspace_fixture();
    publish_workspace(&runtime, &"a".repeat(64), 12.5);
    let request = service_request(&runtime, Some(dir.path()), &HeadlineSpec::default());
    let context = super::RequestContext::new(&runtime, &request);
    let caches = context.caches(Default::default(), unix_now_ms());
    let current = runtime.workspace_spending_path(&caches.workspace.scope_hash);

    std::fs::create_dir(&current).unwrap();
    context.publish(&caches);
    std::fs::remove_dir(&current).unwrap();
    let after_failure = super::current_publication(&runtime, &request).unwrap();
    assert_eq!(after_failure.workspace.tally.year.usd, 12.5);

    context.publish(&caches);
    assert_eq!(runtime.workspace_spending_files(), [current]);
}

#[test]
fn prune_keeps_only_the_current_scope_publication() {
    let dir = tempfile::tempdir().expect("tempdir");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime directory");
    let current = runtime.workspace_spending_path("a");
    let sibling = runtime.workspace_spending_path("b");
    let unrelated = runtime.lane_path("budget.json");
    for path in [&current, &sibling, &unrelated] {
        std::fs::write(path, b"{}").expect("publication");
    }

    super::prune_workspace_spending_siblings(&runtime, "a");

    assert!(current.exists());
    assert!(!sibling.exists());
    assert!(unrelated.exists());
}

fn compute_fleet_spending(
    runtime: &RuntimePaths,
    project_root: Option<&std::path::Path>,
    spec: &HeadlineSpec,
) -> crate::agents::spending::SpendingCaches {
    let mut walker = SpendingWalker::new();
    compute_fleet_spending_with_walker(&mut walker, runtime, project_root, spec)
}

fn compute_fleet_spending_with_walker(
    walker: &mut SpendingWalker,
    runtime: &RuntimePaths,
    project_root: Option<&std::path::Path>,
    spec: &HeadlineSpec,
) -> crate::agents::spending::SpendingCaches {
    let request = service_request(runtime, project_root, spec);
    let context = super::RequestContext::new(runtime, &request);
    super::compute_fleet_spending(walker, &context, true, &mut |_| {})
}

fn walk_fleet_spending(
    walker: &mut SpendingWalker,
    runtime: &RuntimePaths,
    project_root: Option<&std::path::Path>,
    spec: &HeadlineSpec,
    publish: bool,
) -> crate::agents::spending::SpendingCaches {
    let request = service_request(runtime, project_root, spec);
    walk_request(walker, runtime, &request, publish, &mut |_| {})
}

fn walk_request(
    walker: &mut SpendingWalker,
    runtime: &RuntimePaths,
    request: &SpendingServiceRequest,
    publish: bool,
    progress: &mut dyn FnMut(SpendProgress),
) -> crate::agents::spending::SpendingCaches {
    let now_secs = unix_secs_now();
    let files = walker.discover_spending_files(now_secs);
    super::walk_fleet_spending_files(
        walker,
        &super::RequestContext::new(runtime, request),
        if publish {
            super::FleetWalk::Publish
        } else {
            super::FleetWalk::Local
        },
        progress,
        std::sync::Arc::from(files),
        now_secs,
    )
}

fn publish_checkpoint(
    runtime: &RuntimePaths,
    request: &SpendingServiceRequest,
    files: &[super::super::SpendingFile],
    accounts: Vec<super::super::discovery::HistoryAccount>,
    now_secs: u64,
    cache: &SpendingDiskCache,
) {
    let context = super::RequestContext::new(runtime, request);
    super::PublishingWalkObserver {
        context: &context,
        walk: &WalkRequest {
            history: &runtime.spending_history,
            files,
            prices: &Default::default(),
            now_secs,
            origin_overrides: &request.origin_overrides,
            user_inputs: &[],
            scope: Some(&context.scope),
            spec: &request.headline,
        },
        progress: &mut |_| {},
        accounts,
        closed_days: Default::default(),
    }
    .on_interval(cache);
}

fn publish_scope_from_shared_entries(
    walker: &mut SpendingWalker,
    runtime: &RuntimePaths,
    request: &SpendingServiceRequest,
    provider: &ProviderSpendingCache,
    files: &[super::super::SpendingFile],
    now_secs: u64,
) -> Option<crate::agents::spending::WorkspaceSpendingCache> {
    let context = super::RequestContext::new(runtime, request);
    super::workspace_cache_from_shared_entries(
        walker,
        &context,
        context.scope_hash.as_deref().unwrap(),
        provider,
        files,
        true,
        now_secs,
    )
}

fn service_request(
    runtime: &RuntimePaths,
    project_root: Option<&std::path::Path>,
    spec: &HeadlineSpec,
) -> SpendingServiceRequest {
    SpendingServiceRequest::workspace(
        runtime.workspace_id.clone(),
        project_root.map(std::path::Path::to_path_buf),
        Vec::new(),
        None,
        HashMap::new(),
        spec.clone(),
    )
}

fn cached_entry(ts_secs: u64, cost_usd: f64, id: &str) -> CachedEntry {
    CachedEntry {
        ts_secs,
        cost_usd,
        input: 10,
        output: 5,
        cache_write: 0,
        cache_read: 0,
        tool_calls: Default::default(),
        message_id: Some(format!("msg-{id}").into_boxed_str()),
        request_id: Some(format!("req-{id}").into_boxed_str()),
        dedup_key: None,
        thread_id: Some(format!("thread-{id}").into_boxed_str()),
        is_sidechain: false,
        has_speed: false,
        fast: false,
        model: Some("claude-opus-4-8".into()),
        rolled: false,
        timing: None,
    }
}

fn file_cache_entry(path: &std::path::Path, entries: Vec<CachedEntry>) -> FileCacheEntry {
    FileCacheEntry {
        stat: crate::agents::TranscriptStat::from_path(path).expect("transcript stat"),
        cursor: SpendCursor::default(),
        origin_path: None,
        entries,
        unknown_models: BTreeMap::new(),
    }
}

fn claude_cost_line(ts_secs: u64, cost_usd: f64, id: &str) -> String {
    let tod = ts_secs % 86_400;
    format!(
        r#"{{"timestamp":"{}T{:02}:{:02}:{:02}.000Z","costUSD":{cost_usd:.2},"requestId":"req-{id}","message":{{"id":"msg-{id}","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#,
        utc_date(ts_secs),
        tod / 3_600,
        (tod % 3_600) / 60,
        tod % 60
    )
}

fn claude_cost_line_in(ts_secs: u64, cost_usd: f64, id: &str, cwd: &std::path::Path) -> String {
    let tod = ts_secs % 86_400;
    format!(
        r#"{{"timestamp":"{}T{:02}:{:02}:{:02}.000Z","cwd":"{}","costUSD":{cost_usd:.2},"requestId":"req-{id}","message":{{"id":"msg-{id}","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#,
        utc_date(ts_secs),
        tod / 3_600,
        (tod % 3_600) / 60,
        tod % 60,
        cwd.display()
    )
}

fn hold_shared_spending_lock(runtime: &RuntimePaths) -> crate::disk::single_flight::ProducerGuard {
    match coalesce::<()>(&runtime.shared_spending_lock(), Duration::ZERO, 1, || None) {
        Coalesced::Produce(guard) => guard,
        _ => panic!("test must hold the global spending lock"),
    }
}

#[test]
fn fresh_shared_publish_returns_without_walking() {
    let dir = tempfile::tempdir().unwrap();
    let first = RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
        .expect("runtime paths");
    let second = RuntimePaths::under(
        WorkspaceId::from_project_root(&dir.path().join("other")),
        dir.path(),
    )
    .expect("runtime paths");
    first.ensure_dirs().expect("runtime dirs");
    second.ensure_dirs().expect("runtime dirs");
    let published_at = unix_now_ms();
    let mut spending = Spending::default();
    spending.total.headline.usd = 1.23;
    write_provider_spending_cache(
        &first.shared_provider_spending_path(),
        &ProviderSpendingCache {
            refreshed_at_ms: published_at,
            day_cutoff_secs: super::super::local_day_start_secs(published_at / 1000, None).unwrap(),
            month_cutoff_secs: super::super::utc_month_start_secs(published_at / 1000).unwrap(),
            timezone: "UTC".into(),
            chart: crate::agents::spending::ChartSpend {
                today: (published_at / 86_400_000) as i64,
                ..Default::default()
            },
            spending: spending.clone(),
            ..Default::default()
        },
    );
    let cache = compute_fleet_spending(&second, None, &HeadlineSpec::default());

    assert_eq!(cache.provider.refreshed_at_ms, published_at);
    assert_eq!(cache.provider.spending, spending);
}

#[test]
fn fresh_publication_derives_other_rooms_without_fleet_folds() {
    let dir = tempfile::tempdir().unwrap();
    let projects = ["a", "b", "c"].map(|room| dir.path().join(room));
    let runtimes = projects.each_ref().map(|project| {
        let runtime = RuntimePaths::under(WorkspaceId::from_project_root(project), dir.path())
            .expect("runtime paths");
        runtime.ensure_dirs().expect("runtime dirs");
        runtime
    });
    let now_secs = unix_secs_now();
    let files: Vec<_> = projects
        .iter()
        .enumerate()
        .map(|(index, project)| {
            let path = dir.path().join(format!("history-{index}/chat.jsonl"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                claude_cost_line_in(
                    now_secs - 60,
                    index as f64 + 1.25,
                    &index.to_string(),
                    project,
                ),
            )
            .unwrap();
            super::super::SpendingFile {
                adapter: crate::agents::definition_by_kind("claude").unwrap(),
                login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                    "claude",
                )),
                path,
            }
        })
        .collect();
    let _discovered = override_discovered_spending_files_for_test(files.clone());
    let spec = HeadlineSpec {
        mode: SpendWindowMode::Today,
        timezone: Some("UTC".into()),
    };
    let counter = &crate::testkit::WORK_COUNTERS.spending_fleet_folds;
    let mut walker = SpendingWalker::new();
    let mut deltas = Vec::new();
    let mut results = Vec::new();
    for (project, runtime) in projects.iter().zip(&runtimes) {
        let before = counter.load(Ordering::Relaxed);
        results.push(compute_fleet_spending_with_walker(
            &mut walker,
            runtime,
            Some(project),
            &spec,
        ));
        deltas.push(counter.load(Ordering::Relaxed) - before);
    }
    assert!(deltas[0] >= 1, "the first room must walk: {deltas:?}");
    assert_eq!(
        &deltas[1..],
        &[0, 0],
        "fresh rooms must derive only their slice"
    );

    let raw = read_spending_cache(&runtimes[0].shared_spending_cursor_path());
    let counted = super::super::CountedRows::new(&files, &raw);
    for ((project, runtime), result) in projects.iter().zip(&runtimes).zip(results) {
        let scope = SpendScope::from_roots(Some(project), &[]);
        let walked = super::super::aggregate_counted_rollups(
            &files,
            &raw,
            &counted,
            Some(&scope),
            super::super::HeadlineContext {
                user_inputs: &[],
                now_secs,
                spec: &spec,
            },
            Default::default(),
        );
        let expected = crate::agents::spending::WorkspaceSpendingCache::from_scoped(
            &scope.hash(),
            result.provider.refreshed_at_ms,
            walked.workspace,
        );
        assert_eq!(result.workspace, expected);
        assert_eq!(
            read_workspace_spending_cache(&runtime.workspace_spending_path(&scope.hash())),
            expected,
        );
        assert_eq!(result.provider.version, 26);
        assert_eq!(result.workspace.version, 10);
    }
}

struct MultiRoomFixture<const N: usize> {
    dir: tempfile::TempDir,
    projects: [std::path::PathBuf; N],
    runtimes: [RuntimePaths; N],
    files: Vec<super::super::SpendingFile>,
    now_secs: u64,
}

impl<const N: usize> MultiRoomFixture<N> {
    fn new(rooms: [&str; N]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let projects = rooms.map(|room| dir.path().join(room));
        let runtimes = projects.each_ref().map(|project| {
            let runtime = RuntimePaths::under(WorkspaceId::from_project_root(project), dir.path())
                .expect("runtime paths");
            runtime.ensure_dirs().expect("runtime dirs");
            runtime
        });
        let now_secs = unix_secs_now();
        let files = projects
            .iter()
            .enumerate()
            .map(|(index, project)| {
                let path = dir.path().join(format!("history-{index}/chat.jsonl"));
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(
                    &path,
                    claude_cost_line_in(
                        now_secs - 60,
                        index as f64 + 1.25,
                        &index.to_string(),
                        project,
                    ),
                )
                .unwrap();
                super::super::SpendingFile {
                    adapter: crate::agents::definition_by_kind("claude").unwrap(),
                    login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                        "claude",
                    )),
                    path,
                }
            })
            .collect();
        Self {
            dir,
            projects,
            runtimes,
            files,
            now_secs,
        }
    }
}

fn safe_local_zone(now_secs: u64) -> &'static str {
    ["Etc/GMT+8", "UTC", "Etc/GMT-8"]
        .into_iter()
        .find(|zone| {
            super::super::local_day_start_secs(now_secs, Some(zone))
                .is_some_and(|start| ((4 * 3_600)..=(20 * 3_600)).contains(&(now_secs - start)))
        })
        .expect("one 8h-spaced fixed zone is at least 4h from local midnight")
}

#[track_caller]
fn run_with_isolated_rimz_home(test_name: &str, body: impl FnOnce()) {
    const MARKER: &str = "RIMZ_TEST_SPENDING_USER_INPUT_ISOLATED";
    if std::env::var_os(MARKER).is_some() {
        body();
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name, "--nocapture"])
        .env("RIMZ_UNIT_TEST_RIMZ_HOME", home.path().join(".rimz"))
        .env(MARKER, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("running 1 test"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn fresh_publication_derives_other_rooms_without_reopening_user_inputs() {
    run_with_isolated_rimz_home(
        "agents::spending::engine::tests::fresh_publication_derives_other_rooms_without_reopening_user_inputs",
        || {
            let fixture = MultiRoomFixture::new(["a", "b", "c"]);
            for project in &fixture.projects {
                crate::agents::spending::user_input::append(
                    &crate::agents::spending::user_input::UserInputRecord {
                        at: Timestamp::from_second(fixture.now_secs as i64 - 120).unwrap(),
                        kind: crate::ids::AgentKind::new_unchecked("claude"),
                        origin: Some(project.clone()),
                    },
                );
            }
            let _discovered = override_discovered_spending_files_for_test(fixture.files.clone());
            let spec = HeadlineSpec {
                mode: SpendWindowMode::Session,
                timezone: Some(safe_local_zone(fixture.now_secs).into()),
            };
            let mut walker = SpendingWalker::new();
            let mut open_deltas = Vec::new();
            let mut results = Vec::new();
            for (project, runtime) in fixture.projects.iter().zip(&fixture.runtimes) {
                let before = crate::testkit::rotating_log_opens();
                results.push(compute_fleet_spending_with_walker(
                    &mut walker,
                    runtime,
                    Some(project),
                    &spec,
                ));
                open_deltas.push(crate::testkit::rotating_log_opens() - before);
            }
            assert!(
                open_deltas[0] >= 1,
                "the first room must read user inputs: {open_deltas:?}"
            );
            assert_eq!(
                &open_deltas[1..],
                &[0, 0],
                "scope-only rooms must reuse the walker's user-input ledger: {open_deltas:?}"
            );

            let mut ledger = crate::agents::spending::user_input::UserInputLedger::new(
                &crate::disk::paths::logs_dir(),
            );
            let user_inputs = ledger.refresh();
            let raw = read_spending_cache(&fixture.runtimes[0].shared_spending_cursor_path());
            let counted = super::super::CountedRows::new(&fixture.files, &raw);
            for ((project, runtime), result) in
                fixture.projects.iter().zip(&fixture.runtimes).zip(results)
            {
                assert!(result.workspace.tally.headline.usd > 0.0);
                let scope = SpendScope::from_roots(Some(project), &[]);
                let walked = super::super::aggregate_counted_rollups(
                    &fixture.files,
                    &raw,
                    &counted,
                    Some(&scope),
                    super::super::HeadlineContext {
                        user_inputs: &user_inputs,
                        now_secs: fixture.now_secs,
                        spec: &spec,
                    },
                    Default::default(),
                );
                let expected = crate::agents::spending::WorkspaceSpendingCache::from_scoped(
                    &scope.hash(),
                    result.provider.refreshed_at_ms,
                    walked.workspace,
                );
                assert_eq!(result.workspace, expected);
                assert_eq!(
                    read_workspace_spending_cache(&runtime.workspace_spending_path(&scope.hash())),
                    expected,
                );
            }
        },
    );
}

#[test]
fn user_input_append_is_seen_on_scope_only_and_walk_paths() {
    run_with_isolated_rimz_home(
        "agents::spending::engine::tests::user_input_append_is_seen_on_scope_only_and_walk_paths",
        || {
            let fixture = MultiRoomFixture::new(["a", "b"]);
            let _discovered = override_discovered_spending_files_for_test(fixture.files);
            crate::agents::spending::user_input::append(
                &crate::agents::spending::user_input::UserInputRecord {
                    at: Timestamp::from_second(fixture.now_secs as i64 - 120).unwrap(),
                    kind: crate::ids::AgentKind::new_unchecked("claude"),
                    origin: Some(fixture.dir.path().join("unrelated")),
                },
            );
            let spec = HeadlineSpec::default();
            let mut walker = SpendingWalker::new();

            let first_a = compute_fleet_spending_with_walker(
                &mut walker,
                &fixture.runtimes[0],
                Some(&fixture.projects[0]),
                &spec,
            );
            assert_eq!(first_a.workspace.tally.headline.usd, 0.0);

            let before_b_unchanged = crate::testkit::rotating_log_opens();
            let first_b = compute_fleet_spending_with_walker(
                &mut walker,
                &fixture.runtimes[1],
                Some(&fixture.projects[1]),
                &spec,
            );
            assert_eq!(
                crate::testkit::rotating_log_opens() - before_b_unchanged,
                0,
                "unchanged scope-only derive must not reopen the user-input log"
            );
            assert_eq!(first_b.workspace.tally.headline.usd, 0.0);

            let scope_b_hash = SpendScope::from_roots(Some(&fixture.projects[1]), &[]).hash();
            std::fs::remove_file(fixture.runtimes[1].workspace_spending_path(&scope_b_hash))
                .unwrap();
            crate::agents::spending::user_input::append(
                &crate::agents::spending::user_input::UserInputRecord {
                    at: Timestamp::from_second(fixture.now_secs as i64 - 120).unwrap(),
                    kind: crate::ids::AgentKind::new_unchecked("claude"),
                    origin: Some(fixture.projects[1].clone()),
                },
            );
            let second_b = compute_fleet_spending_with_walker(
                &mut walker,
                &fixture.runtimes[1],
                Some(&fixture.projects[1]),
                &spec,
            );
            assert!((second_b.workspace.tally.headline.usd - 2.25).abs() < 1e-9);

            let scope_a_hash = SpendScope::from_roots(Some(&fixture.projects[0]), &[]).hash();
            std::fs::remove_file(fixture.runtimes[0].shared_provider_spending_path()).unwrap();
            std::fs::remove_file(fixture.runtimes[0].workspace_spending_path(&scope_a_hash))
                .unwrap();
            crate::agents::spending::user_input::append(
                &crate::agents::spending::user_input::UserInputRecord {
                    at: Timestamp::from_second(fixture.now_secs as i64 - 120).unwrap(),
                    kind: crate::ids::AgentKind::new_unchecked("claude"),
                    origin: Some(fixture.projects[0].clone()),
                },
            );
            let second_a = compute_fleet_spending_with_walker(
                &mut walker,
                &fixture.runtimes[0],
                Some(&fixture.projects[0]),
                &spec,
            );
            assert!((second_a.workspace.tally.headline.usd - 1.25).abs() < 1e-9);

            std::fs::remove_file(fixture.runtimes[0].workspace_spending_path(&scope_a_hash))
                .unwrap();
            let before_a_unchanged = crate::testkit::rotating_log_opens();
            let third_a = compute_fleet_spending_with_walker(
                &mut walker,
                &fixture.runtimes[0],
                Some(&fixture.projects[0]),
                &spec,
            );
            assert_eq!(crate::testkit::rotating_log_opens() - before_a_unchanged, 0);
            assert!((third_a.workspace.tally.headline.usd - 1.25).abs() < 1e-9);
        },
    );
}

#[test]
fn shared_spending_lock_serves_the_elected_publish_to_a_contender() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");

    let guard = match coalesce::<crate::agents::spending::ProviderSpendingCache>(
        &runtime.shared_spending_lock(),
        Duration::ZERO,
        1,
        || None,
    ) {
        Coalesced::Produce(guard) => guard,
        _ => panic!("first contender must hold the shared spending election"),
    };

    let published_at = unix_now_ms();
    let mut spending = Spending::default();
    spending.total.headline.usd = 4.56;
    let polls = AtomicU32::new(0);
    let outcome = coalesce(&runtime.shared_spending_lock(), Duration::ZERO, 3, || {
        if polls.fetch_add(1, Ordering::SeqCst) == 1 {
            write_provider_spending_cache(
                &runtime.shared_provider_spending_path(),
                &ProviderSpendingCache {
                    refreshed_at_ms: published_at,
                    day_cutoff_secs: super::super::local_day_start_secs(published_at / 1000, None)
                        .unwrap(),
                    month_cutoff_secs: super::super::utc_month_start_secs(published_at / 1000)
                        .unwrap(),
                    timezone: "UTC".into(),
                    chart: crate::agents::spending::ChartSpend {
                        today: (published_at / 86_400_000) as i64,
                        ..Default::default()
                    },
                    spending: spending.clone(),
                    ..Default::default()
                },
            );
        }
        let cache = crate::agents::spending::read_provider_spending_cache(
            &runtime.shared_provider_spending_path(),
        );
        cache.is_fresh(unix_now_ms()).then_some(cache)
    });

    drop(guard);
    let Coalesced::Shared(cache) = outcome else {
        panic!("a contender must consume the elected producer's publish");
    };
    assert_eq!(cache.refreshed_at_ms, published_at);
    assert_eq!(cache.spending, spending);
}

#[test]
fn produce_local_serves_published_within_grace() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let transcript = dir.path().join("claude.jsonl");
    std::fs::write(
        &transcript,
        claude_cost_line(unix_secs_now(), 9.0, "deleted"),
    )
    .expect("transcript");
    let _discovered =
        override_discovered_spending_files_for_test(vec![super::super::SpendingFile {
            adapter: crate::agents::definition_by_kind("claude").unwrap(),
            login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                "claude",
            )),
            path: transcript.clone(),
        }]);
    std::fs::remove_file(&transcript).expect("delete transcript");

    let now_ms = unix_now_ms();
    let published_at = now_ms.saturating_sub(SPENDING_TTL.as_millis() as u64 + 1_000);
    let mut spending = Spending::default();
    spending.total.headline.usd = 4.56;
    spending.total.year.usd = 4.56;
    write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &ProviderSpendingCache {
            refreshed_at_ms: published_at,
            day_cutoff_secs: super::super::local_day_start_secs(now_ms / 1000, None).unwrap(),
            month_cutoff_secs: super::super::utc_month_start_secs(now_ms / 1000).unwrap(),
            timezone: "UTC".into(),
            chart: crate::agents::spending::ChartSpend {
                today: (now_ms / 86_400_000) as i64,
                ..Default::default()
            },
            spending: spending.clone(),
            ..Default::default()
        },
    );
    let _held = hold_shared_spending_lock(&runtime);
    let mut walker = SpendingWalker::new();

    let caches =
        compute_fleet_spending_with_walker(&mut walker, &runtime, None, &HeadlineSpec::default());

    assert_eq!(caches.provider.refreshed_at_ms, published_at);
    assert_eq!(caches.provider.spending, spending);
}

#[test]
fn produce_local_walk_seeds_from_cursor_cache() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let transcript = dir.path().join("claude.jsonl");
    let now_secs = unix_secs_now();
    std::fs::write(&transcript, claude_cost_line(now_secs, 9.0, "live")).expect("transcript");
    let _discovered =
        override_discovered_spending_files_for_test(vec![super::super::SpendingFile {
            adapter: crate::agents::definition_by_kind("claude").unwrap(),
            login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                "claude",
            )),
            path: transcript.clone(),
        }]);

    let mut raw = read_spending_cache(&runtime.shared_spending_cursor_path());
    raw.files.insert(
        transcript.to_string_lossy().into_owned(),
        file_cache_entry(&transcript, vec![cached_entry(now_secs, 2.25, "cached")]),
    );
    write_spending_cache(&runtime.shared_spending_cursor_path(), &raw);

    let mut stale = Spending::default();
    stale.total.headline.usd = 99.0;
    let stale_at = unix_now_ms().saturating_sub(SPENDING_STALE_GRACE.as_millis() as u64 + 1_000);
    write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &ProviderSpendingCache {
            refreshed_at_ms: stale_at,
            spending: stale,
            ..Default::default()
        },
    );
    let _held = hold_shared_spending_lock(&runtime);
    let mut walker = SpendingWalker::new();

    let caches = compute_fleet_spending_with_walker(
        &mut walker,
        &runtime,
        None,
        &HeadlineSpec {
            mode: SpendWindowMode::Today,
            timezone: Some("UTC".to_owned()),
        },
    );

    assert!((caches.provider.spending.total.headline.usd - 2.25).abs() < 1e-9);
    assert!((caches.provider.spending.total.year.usd - 2.25).abs() < 1e-9);
    assert_eq!(
        read_provider_spending_cache(&runtime.shared_provider_spending_path()).refreshed_at_ms,
        stale_at,
        "local fallback does not publish while another producer owns the lock"
    );
}

#[test]
fn walk_local_stays_memory_only_while_publishing_walk_writes_provider_cache() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let transcript = dir.path().join("claude.jsonl");
    let now_secs = unix_secs_now();
    std::fs::write(&transcript, claude_cost_line(now_secs, 2.5, "publish")).expect("transcript");
    let _discovered =
        override_discovered_spending_files_for_test(vec![super::super::SpendingFile {
            adapter: crate::agents::definition_by_kind("claude").unwrap(),
            login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                "claude",
            )),
            path: transcript,
        }]);
    let spec = HeadlineSpec {
        mode: SpendWindowMode::Today,
        timezone: Some("UTC".to_owned()),
    };

    let mut local_walker = SpendingWalker::new();
    let local = walk_fleet_spending(&mut local_walker, &runtime, None, &spec, false);

    assert!((local.provider.spending.total.year.usd - 2.5).abs() < 1e-9);
    assert_eq!(
        read_provider_spending_cache(&runtime.shared_provider_spending_path()).refreshed_at_ms,
        0,
        "local fallback must not publish provider-spending.json"
    );

    let mut publishing_walker = SpendingWalker::new();
    let published = walk_fleet_spending(&mut publishing_walker, &runtime, None, &spec, true);
    let on_disk = read_provider_spending_cache(&runtime.shared_provider_spending_path());

    assert_eq!(on_disk.version, PROVIDER_SPENDING_VERSION);
    assert!((published.provider.spending.total.year.usd - 2.5).abs() < 1e-9);
    assert!((on_disk.spending.total.year.usd - 2.5).abs() < 1e-9);
}

#[test]
fn walk_local_builds_workspace_cache_without_publishing() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let project = dir.path().join("repo");
    let transcript = dir.path().join("claude.jsonl");
    let now_secs = unix_secs_now();
    std::fs::write(
        &transcript,
        claude_cost_line_in(now_secs, 2.5, "local", &project),
    )
    .expect("transcript");
    let _discovered =
        override_discovered_spending_files_for_test(vec![super::super::SpendingFile {
            adapter: crate::agents::definition_by_kind("claude").unwrap(),
            login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                "claude",
            )),
            path: transcript,
        }]);
    let scope = SpendScope::for_workspace(Some(&project), &[], None);
    let scope_hash = scope.hash();
    let previous = crate::agents::spending::WorkspaceSpendingCache {
        refreshed_at_ms: 10_000,
        scope_hash: scope_hash.clone(),
        live_baselines: BTreeMap::from([("claude:old".to_owned(), 1.0)]),
        ..Default::default()
    };
    let workspace_path = runtime.workspace_spending_path(&scope_hash);
    write_workspace_spending_cache(&workspace_path, &previous);
    let before_bytes = std::fs::read(&workspace_path).expect("workspace cache");
    let spec = HeadlineSpec {
        mode: SpendWindowMode::Today,
        timezone: Some("UTC".to_owned()),
    };
    let mut walker = SpendingWalker::new();

    let local = walk_fleet_spending(&mut walker, &runtime, Some(&project), &spec, false);

    assert!((local.workspace.tally.headline.usd - 2.5).abs() < 1e-9);
    assert_eq!(local.workspace.live_baselines.len(), 1);
    assert_eq!(
        std::fs::read(&workspace_path).expect("workspace cache"),
        before_bytes,
        "local fallback computes workspace cache for its own frame without publishing"
    );
}

#[test]
fn publishing_walk_observer_checkpoints_workspace_live_baselines() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&project), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let scope = SpendScope::from_roots(Some(&project), &[]);
    let scope_hash = scope.hash();
    let transcript = dir.path().join("claude.jsonl");
    let now_secs = unix_secs_now();
    let raw = {
        let mut cache = read_spending_cache(&runtime.shared_spending_cursor_path());
        cache.files.insert(
            transcript.to_string_lossy().into_owned(),
            FileCacheEntry {
                stat: crate::agents::TranscriptStat {
                    mtime_secs: 1,
                    len: 1,
                    ..crate::agents::TranscriptStat::default()
                },
                cursor: SpendCursor::default(),
                origin_path: Some(project.clone()),
                entries: vec![CachedEntry {
                    ts_secs: now_secs,
                    cost_usd: 1.25,
                    input: 10,
                    output: 5,
                    cache_write: 0,
                    cache_read: 0,
                    tool_calls: Default::default(),
                    message_id: Some("msg-1".into()),
                    request_id: Some("req-1".into()),
                    dedup_key: None,
                    thread_id: None,
                    is_sidechain: false,
                    has_speed: false,
                    fast: false,
                    model: None,
                    rolled: false,
                    timing: None,
                }],
                unknown_models: BTreeMap::new(),
            },
        );
        cache
    };
    let files = vec![super::super::SpendingFile {
        adapter: crate::agents::definition_by_kind("claude").unwrap(),
        login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
        path: transcript,
    }];
    let spec = HeadlineSpec {
        mode: SpendWindowMode::Today,
        timezone: Some("UTC".to_owned()),
    };
    let request = service_request(&runtime, Some(&project), &spec);
    publish_checkpoint(&runtime, &request, &files, Vec::new(), now_secs, &raw);

    let workspace = read_workspace_spending_cache(&runtime.workspace_spending_path(&scope_hash));
    assert!((workspace.tally.headline.usd - 1.25).abs() < 1e-9);
    assert_eq!(workspace.live_baselines.len(), 1);
    assert_eq!(
        workspace.live_baselines.values().copied().sum::<f64>(),
        1.25
    );
}

#[test]
fn workspace_cache_derives_from_shared_entries_while_global_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let other_project = dir.path().join("other");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&other_project), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");

    let project = dir.path().join("repo");
    let scope = SpendScope::from_roots(Some(&project), &[]);
    let scope_hash = scope.hash();
    let transcript = dir.path().join("claude.jsonl");
    let now_secs = unix_secs_now();
    let mut raw = read_spending_cache(&runtime.shared_spending_cursor_path());
    raw.files.insert(
        transcript.to_string_lossy().into_owned(),
        FileCacheEntry {
            stat: crate::agents::TranscriptStat {
                mtime_secs: 1,
                len: 1,
                ..crate::agents::TranscriptStat::default()
            },
            cursor: SpendCursor::default(),
            origin_path: Some(project.clone()),
            entries: vec![CachedEntry {
                ts_secs: now_secs,
                cost_usd: 1.25,
                input: 10,
                output: 5,
                cache_write: 0,
                cache_read: 0,
                tool_calls: Default::default(),
                message_id: Some("msg-1".into()),
                request_id: Some("req-1".into()),
                dedup_key: None,
                thread_id: None,
                is_sidechain: false,
                has_speed: false,
                fast: false,
                model: None,
                rolled: false,
                timing: None,
            }],
            unknown_models: BTreeMap::new(),
        },
    );
    write_spending_cache(&runtime.shared_spending_cursor_path(), &raw);

    let mut spending = Spending::default();
    spending.total.headline.usd = 1.25;
    spending.total.year.usd = 1.25;
    let provider = ProviderSpendingCache {
        version: PROVIDER_SPENDING_VERSION,
        refreshed_at_ms: unix_now_ms(),
        spending,
        ..ProviderSpendingCache::default()
    };

    let _held = match coalesce::<()>(&runtime.shared_spending_lock(), Duration::ZERO, 1, || None) {
        Coalesced::Produce(guard) => guard,
        _ => panic!("test must hold the global spending lock"),
    };
    let files = vec![super::super::SpendingFile {
        adapter: crate::agents::definition_by_kind("claude").unwrap(),
        login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
        path: transcript,
    }];
    let stale_hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    crate::agents::spending::write_workspace_spending_cache(
        &runtime.workspace_spending_path(stale_hash),
        &crate::agents::spending::WorkspaceSpendingCache {
            refreshed_at_ms: unix_now_ms(),
            scope_hash: stale_hash.to_owned(),
            ..Default::default()
        },
    );
    assert!(runtime.workspace_spending_path(stale_hash).exists());

    let request = service_request(
        &runtime,
        Some(&project),
        &HeadlineSpec {
            mode: SpendWindowMode::Today,
            timezone: Some("UTC".to_owned()),
        },
    );
    let workspace = publish_scope_from_shared_entries(
        &mut SpendingWalker::new(),
        &runtime,
        &request,
        &provider,
        &files,
        now_secs,
    )
    .expect("workspace cache derives from the shared cursor cache");

    assert!((workspace.tally.headline.usd - 1.25).abs() < 1e-9);
    assert_eq!(
        read_workspace_spending_cache(&runtime.workspace_spending_path(&scope_hash)).tally,
        workspace.tally
    );
    assert!(
        !runtime.workspace_spending_path(stale_hash).exists(),
        "producer publishing the current scope prunes old per-hash workspace caches"
    );
}

#[test]
fn workspace_cache_from_shared_entries_publishes_live_exclusions() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&project), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let scope = SpendScope::from_roots(Some(&project), &[]);
    let transcript = dir.path().join("claude.jsonl");
    let now_secs = unix_secs_now();
    let mut raw = read_spending_cache(&runtime.shared_spending_cursor_path());
    raw.files.insert(
        transcript.to_string_lossy().into_owned(),
        FileCacheEntry {
            stat: crate::agents::TranscriptStat {
                mtime_secs: 1,
                len: 1,
                ..crate::agents::TranscriptStat::default()
            },
            cursor: SpendCursor::default(),
            origin_path: Some(project.clone()),
            entries: vec![CachedEntry {
                ts_secs: now_secs,
                cost_usd: 1.25,
                input: 10,
                output: 5,
                cache_write: 0,
                cache_read: 0,
                tool_calls: Default::default(),
                message_id: Some("msg-1".into()),
                request_id: Some("req-1".into()),
                dedup_key: None,
                thread_id: None,
                is_sidechain: false,
                has_speed: false,
                fast: false,
                model: None,
                rolled: false,
                timing: None,
            }],
            unknown_models: BTreeMap::new(),
        },
    );
    write_spending_cache(&runtime.shared_spending_cursor_path(), &raw);
    let files = vec![super::super::SpendingFile {
        adapter: crate::agents::definition_by_kind("claude").unwrap(),
        login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
        path: transcript,
    }];
    let spec = HeadlineSpec {
        mode: SpendWindowMode::Today,
        timezone: Some("UTC".to_owned()),
    };
    let scoped = super::super::tests::compute_scoped_spending_checked(
        &files,
        &raw,
        &[],
        &scope,
        now_secs,
        &spec,
    );
    let mut spending = Spending::default();
    spending.total.headline.usd = 1.25;
    spending.total.year.usd = 1.25;
    let provider = ProviderSpendingCache {
        version: PROVIDER_SPENDING_VERSION,
        refreshed_at_ms: unix_now_ms(),
        spending,
        ..ProviderSpendingCache::default()
    };
    let request = service_request(&runtime, Some(&project), &spec);
    let workspace = publish_scope_from_shared_entries(
        &mut SpendingWalker::new(),
        &runtime,
        &request,
        &provider,
        &files,
        now_secs,
    )
    .expect("workspace cache derives from the shared cursor cache");

    assert!((workspace.tally.headline.usd - 1.25).abs() < 1e-9);
    assert_eq!(workspace.headline_cutoff_secs, scoped.headline_cutoff_secs);
    assert_eq!(workspace.live_baselines, scoped.live_baselines);
    let fresh = super::RequestContext::new(&runtime, &request)
        .fresh_workspace(unix_now_ms())
        .expect("fresh workspace cache");
    assert_eq!(fresh, workspace);
}

#[test]
fn producer_missing_scope_applies_live_origin_before_reusing_warm_memo() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&project), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let scope = SpendScope::from_roots(Some(&project), &[]);
    let transcript = dir.path().join("claude.jsonl");
    std::fs::write(&transcript, b"").expect("transcript");
    let now_secs = unix_secs_now();
    let mut raw = read_spending_cache(&runtime.shared_spending_cursor_path());
    raw.files.insert(
        transcript.to_string_lossy().into_owned(),
        FileCacheEntry {
            stat: crate::agents::TranscriptStat::from_path(&transcript).unwrap(),
            cursor: SpendCursor::default(),
            origin_path: None,
            entries: vec![CachedEntry {
                ts_secs: now_secs,
                cost_usd: 1.25,
                input: 10,
                output: 5,
                cache_write: 0,
                cache_read: 0,
                tool_calls: Default::default(),
                message_id: Some("msg-1".into()),
                request_id: Some("req-1".into()),
                dedup_key: None,
                thread_id: None,
                is_sidechain: false,
                has_speed: false,
                fast: false,
                model: None,
                rolled: false,
                timing: None,
            }],
            unknown_models: BTreeMap::new(),
        },
    );
    write_spending_cache(&runtime.shared_spending_cursor_path(), &raw);
    let files = vec![super::super::SpendingFile {
        adapter: crate::agents::definition_by_kind("claude").unwrap(),
        login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
        path: transcript.clone(),
    }];
    let spec = HeadlineSpec {
        mode: SpendWindowMode::Today,
        timezone: Some("UTC".to_owned()),
    };

    let provider = ProviderSpendingCache {
        version: PROVIDER_SPENDING_VERSION,
        refreshed_at_ms: 1_000,
        ..Default::default()
    };
    let mut walker = SpendingWalker::new();
    let mut request = service_request(&runtime, Some(&project), &spec);
    request.origin_overrides = HashMap::from([(transcript.clone(), project.clone())]);
    let included = publish_scope_from_shared_entries(
        &mut walker,
        &runtime,
        &request,
        &provider,
        &files,
        now_secs,
    )
    .expect("producer derives the missing scope");

    assert!((included.tally.headline.usd - 1.25).abs() < 1e-9);
    assert_eq!(included.live_baselines.len(), 1);
    assert_eq!(included.live_baselines.values().copied().sum::<f64>(), 1.25);
    assert_eq!(
        read_spending_cache(&runtime.shared_spending_cursor_path())
            .files
            .get(&transcript.to_string_lossy().into_owned())
            .and_then(|entry| entry.origin_path.as_ref()),
        Some(&project)
    );

    let prices = crate::agents::pricing::PriceBook::default();
    let origin_overrides = std::collections::HashMap::new();
    let user_inputs = Vec::new();
    let request = crate::agents::spending::WalkRequest {
        history: &runtime.spending_history,
        files: &files,
        prices: &prices,
        now_secs: now_secs + 1,
        origin_overrides: &origin_overrides,
        user_inputs: &user_inputs,
        scope: Some(&scope),
        spec: &spec,
    };
    let warm = walker.walk_local(
        &runtime.shared_spending_cursor_path(),
        &request,
        &mut crate::agents::spending::SilentWalk,
    );
    assert!(!warm.stats.cache_parsed);
    assert_eq!(warm.stats.dedup_passes, 0);
}

#[test]
fn workspace_cache_from_shared_entries_serves_young_previous_regression() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&project), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let scope = SpendScope::from_roots(Some(&project), &[]);
    let scope_hash = scope.hash();
    let transcript = dir.path().join("claude.jsonl");
    std::fs::write(&transcript, b"").expect("transcript");
    let mut raw = read_spending_cache(&runtime.shared_spending_cursor_path());
    raw.files.insert(
        transcript.to_string_lossy().into_owned(),
        FileCacheEntry {
            stat: crate::agents::TranscriptStat {
                mtime_secs: 1,
                ..crate::agents::TranscriptStat::default()
            },
            cursor: SpendCursor::default(),
            origin_path: Some(project.clone()),
            entries: Vec::new(),
            unknown_models: BTreeMap::new(),
        },
    );
    write_spending_cache(&runtime.shared_spending_cursor_path(), &raw);
    let files = vec![super::super::SpendingFile {
        adapter: crate::agents::definition_by_kind("claude").unwrap(),
        login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude")),
        path: transcript,
    }];
    let mut spending = Spending::default();
    spending.total.year.usd = 10.0;
    let provider = ProviderSpendingCache {
        version: PROVIDER_SPENDING_VERSION,
        refreshed_at_ms: unix_now_ms(),
        spending,
        ..ProviderSpendingCache::default()
    };
    let mut prev_tally = crate::agents::spending::SpendTally::default();
    prev_tally.headline.usd = 5.0;
    let spec = HeadlineSpec {
        mode: SpendWindowMode::Today,
        timezone: Some("UTC".to_owned()),
    };
    let day_cutoff_secs = Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .start_of_day()
        .expect("UTC day start")
        .timestamp()
        .as_second() as u64;
    let prev = crate::agents::spending::WorkspaceSpendingCache {
        refreshed_at_ms: unix_now_ms(),
        scope_hash: scope_hash.clone(),
        tally: prev_tally.clone(),
        headline_cutoff_secs: day_cutoff_secs,
        day_cutoff_secs,
        live_baselines: BTreeMap::from([("claude:old".to_owned(), 1.0)]),
        ..Default::default()
    };
    write_workspace_spending_cache(&runtime.workspace_spending_path(&scope_hash), &prev);

    let request = service_request(&runtime, Some(&project), &spec);
    let served = publish_scope_from_shared_entries(
        &mut SpendingWalker::new(),
        &runtime,
        &request,
        &provider,
        &files,
        unix_secs_now(),
    )
    .expect("workspace cache derives from shared entries");

    assert_eq!(served.tally, prev_tally);
    assert_eq!(served.live_baselines, prev.live_baselines);

    let old = crate::agents::spending::WorkspaceSpendingCache {
        refreshed_at_ms: unix_now_ms()
            .saturating_sub(crate::agents::spending::SESSION_GAP_SECS * 1_000 + 1),
        ..prev
    };
    write_workspace_spending_cache(&runtime.workspace_spending_path(&scope_hash), &old);
    let reset = publish_scope_from_shared_entries(
        &mut SpendingWalker::new(),
        &runtime,
        &request,
        &provider,
        &files,
        unix_secs_now(),
    )
    .expect("workspace cache derives from shared entries");

    assert_eq!(reset.tally.headline.usd, 0.0);
    assert!(reset.live_baselines.is_empty());
}

#[test]
fn workspace_regression_guard_never_carries_spend_across_local_midnight() {
    let now_ms = unix_now_ms();
    let prev = crate::agents::spending::WorkspaceSpendingCache {
        version: crate::agents::spending::WORKSPACE_SPENDING_VERSION,
        refreshed_at_ms: now_ms,
        scope_hash: "scope".to_owned(),
        tally: crate::agents::spending::SpendTally {
            headline: crate::agents::spending::SpendWindow {
                usd: 5.0,
                ..Default::default()
            },
            ..Default::default()
        },
        day: crate::agents::spending::SpendWindow {
            usd: 20.0,
            ..Default::default()
        },
        day_cutoff_secs: 100,
        ..Default::default()
    };
    let next = crate::agents::spending::WorkspaceSpendingCache {
        refreshed_at_ms: now_ms + 1,
        day: crate::agents::spending::SpendWindow {
            usd: 0.25,
            ..Default::default()
        },
        day_cutoff_secs: 200,
        ..prev.clone()
    };

    assert_eq!(
        super::serve_prev_on_young_regression(prev, next.clone(), now_ms + 1),
        next
    );
}

#[test]
fn workspace_regression_guard_propagates_a_genuine_burst_end() {
    let now_ms = unix_now_ms();
    let prev = crate::agents::spending::WorkspaceSpendingCache {
        version: crate::agents::spending::WORKSPACE_SPENDING_VERSION,
        refreshed_at_ms: now_ms,
        scope_hash: "scope".to_owned(),
        tally: crate::agents::spending::SpendTally {
            headline: crate::agents::spending::SpendWindow {
                usd: 5.0,
                ..Default::default()
            },
            ..Default::default()
        },
        headline_cutoff_secs: 100,
        day_cutoff_secs: 50,
        ..Default::default()
    };
    let next = crate::agents::spending::WorkspaceSpendingCache {
        refreshed_at_ms: now_ms + 1,
        tally: Default::default(),
        headline_cutoff_secs: crate::agents::spending::NO_BURST_CUTOFF,
        ..prev.clone()
    };

    assert_eq!(
        super::serve_prev_on_young_regression(prev, next.clone(), now_ms + 1),
        next
    );
}

#[test]
fn producer_publishes_compacted_shared_spending_cache() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let transcript = dir.path().join("claude.jsonl");
    std::fs::write(&transcript, b"").expect("transcript");
    let now_secs = unix_secs_now();
    let old_a = CachedEntry {
        ts_secs: now_secs - 40 * 86_400,
        cost_usd: 1.0,
        input: 10,
        output: 5,
        cache_write: 0,
        cache_read: 0,
        tool_calls: Default::default(),
        message_id: None,
        request_id: None,
        dedup_key: None,
        thread_id: Some("old".into()),
        is_sidechain: false,
        has_speed: false,
        fast: false,
        model: Some("claude-opus-4-8".into()),
        rolled: false,
        timing: None,
    };
    let old_b = CachedEntry {
        cost_usd: 2.0,
        ..old_a.clone()
    };
    let key = transcript.to_string_lossy().into_owned();
    let mut raw = read_spending_cache(&runtime.shared_spending_cursor_path());
    raw.files.insert(
        key.clone(),
        FileCacheEntry {
            stat: crate::agents::TranscriptStat::from_path(&transcript).unwrap(),
            cursor: SpendCursor::default(),
            origin_path: None,
            entries: vec![old_a, old_b],
            unknown_models: BTreeMap::new(),
        },
    );
    write_spending_cache(&runtime.shared_spending_cursor_path(), &raw);
    let before_len = std::fs::metadata(runtime.shared_spending_cursor_path())
        .expect("seed spending cache")
        .len();
    let _discovered =
        override_discovered_spending_files_for_test(vec![super::super::SpendingFile {
            adapter: crate::agents::definition_by_kind("claude").unwrap(),
            login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                "claude",
            )),
            path: transcript,
        }]);
    let caches = compute_fleet_spending(&runtime, None, &HeadlineSpec::default());

    assert_eq!(caches.provider.spending.total.year.usd, 3.0);
    let compacted = read_spending_cache(&runtime.shared_spending_cursor_path());
    let entries = &compacted.files[&key].entries;
    assert_eq!(entries.len(), 1);
    assert!(entries[0].rolled);
    assert_eq!(entries[0].cost_usd, 3.0);
    assert!(
        std::fs::metadata(runtime.shared_spending_cursor_path())
            .expect("compacted spending cache")
            .len()
            < before_len,
        "producer writes back the compacted cursor cache"
    );
}

#[test]
fn empty_discovery_preserves_prior_nonzero_provider_publish() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = WorkspaceId::from_project_root(dir.path());
    let runtime = RuntimePaths::under(workspace.clone(), dir.path()).expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let project = dir.path().join("repo");
    let scope = SpendScope::for_workspace(Some(&project), &[], None);
    let scope_hash = scope.hash();

    let mut spending = Spending::default();
    spending.total.headline.usd = 981.0;
    spending.total.year.usd = 981.0;
    write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &ProviderSpendingCache {
            refreshed_at_ms: 1,
            spending,
            ..Default::default()
        },
    );
    let mut workspace_tally = crate::agents::SpendTally::default();
    workspace_tally.headline.usd = 42.0;
    workspace_tally.year.usd = 42.0;
    write_workspace_spending_cache(
        &runtime.workspace_spending_path(&scope_hash),
        &crate::agents::spending::WorkspaceSpendingCache {
            refreshed_at_ms: 1,
            scope_hash: scope_hash.clone(),
            tally: workspace_tally,
            ..Default::default()
        },
    );

    let _discovered = override_discovered_spending_files_for_test(Vec::new());
    let cache = compute_fleet_spending(&runtime, Some(&project), &HeadlineSpec::default());

    assert_eq!(
        cache.provider.spending.total.headline.usd, 981.0,
        "a transient empty transcript discovery must not publish a fresh zero"
    );
    assert_eq!(
        cache.workspace.tally.headline.usd, 42.0,
        "the matching workspace cache is kept with the retained provider publish"
    );
    let published = read_provider_spending_cache(&runtime.shared_provider_spending_path());
    assert_eq!(
        published.refreshed_at_ms, 1,
        "the stale non-zero provider cache is returned, not overwritten as fresh"
    );
    assert_eq!(published.spending.total.headline.usd, 981.0);
}

fn default_login_file(kind: &'static str, path: &std::path::Path) -> super::super::SpendingFile {
    super::super::SpendingFile {
        adapter: crate::agents::definition_by_kind(kind).unwrap(),
        login: crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(kind)),
        path: path.to_path_buf(),
    }
}

fn published_total_year_usd(runtime: &RuntimePaths) -> f64 {
    read_provider_spending_cache(&runtime.shared_provider_spending_path())
        .spending
        .total
        .year
        .usd
}

#[test]
fn fresh_walker_behind_the_publication_never_lowers_published_spend() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    let steady = dir.path().join("steady.jsonl");
    let growing = dir.path().join("growing.jsonl");
    let now_secs = unix_secs_now();
    std::fs::write(&steady, claude_cost_line(now_secs, 2.5, "steady")).expect("transcript");
    std::fs::write(&growing, claude_cost_line(now_secs, 1.25, "first")).expect("transcript");
    let _discovered = override_discovered_spending_files_for_test(vec![
        default_login_file("claude", &steady),
        default_login_file("claude", &growing),
    ]);
    let spec = HeadlineSpec::default();

    let mut warm = SpendingWalker::new();
    walk_fleet_spending(&mut warm, &runtime, None, &spec, true);
    std::fs::write(
        &growing,
        format!(
            "{}\n{}",
            claude_cost_line(now_secs, 1.25, "first"),
            claude_cost_line(now_secs, 4.0, "second")
        ),
    )
    .expect("transcript");
    walk_fleet_spending(&mut warm, &runtime, None, &spec, true);
    let published = published_total_year_usd(&runtime);
    assert_eq!(published, 7.75);
    let cursor = read_spending_cache(&runtime.shared_spending_cursor_path());
    assert_eq!(
        cursor.file(&growing).unwrap().entries.len(),
        1,
        "the cursor on disk must trail the publication"
    );

    let request = service_request(&runtime, None, &spec);
    let mut seen = Vec::new();
    walk_request(
        &mut SpendingWalker::new(),
        &runtime,
        &request,
        true,
        &mut |_| seen.push(published_total_year_usd(&runtime)),
    );

    assert!(
        seen.iter().all(|usd| *usd >= published),
        "a checkpoint lowered the published total below {published}: {seen:?}"
    );
    assert_eq!(published_total_year_usd(&runtime), 7.75);
}

fn checkpoint_one_claude_ten_codex(runtime: &RuntimePaths, project: &std::path::Path) {
    let now_secs = unix_secs_now();
    let claude = project.join("claude.jsonl");
    let codex = project.join("codex.jsonl");
    let mut raw = read_spending_cache(&runtime.shared_spending_cursor_path());
    for (path, usd, id) in [(&claude, 1.0, "claude"), (&codex, 10.0, "codex")] {
        std::fs::write(path, "").expect("transcript");
        raw.files.insert(
            path.to_string_lossy().into_owned(),
            file_cache_entry(path, vec![cached_entry(now_secs, usd, id)]),
        );
    }
    let files = [
        default_login_file("claude", &claude),
        default_login_file("codex", &codex),
    ];
    let request = service_request(runtime, Some(project), &HeadlineSpec::default());
    publish_checkpoint(runtime, &request, &files, Vec::new(), now_secs, &raw);
}

fn claude_only_publication(year_usd: f64) -> ProviderSpendingCache {
    single_kind_publication("claude", year_usd)
}

fn single_kind_publication(kind: &str, year_usd: f64) -> ProviderSpendingCache {
    let mut tally = crate::agents::SpendTally::default();
    tally.year.usd = year_usd;
    let kind_login = crate::ids::AgentKind::new_unchecked(kind);
    ProviderSpendingCache {
        version: PROVIDER_SPENDING_VERSION,
        refreshed_at_ms: 1,
        spending: Spending {
            total: tally.clone(),
            by_provider: BTreeMap::from([(kind.to_owned(), tally.clone())]),
            by_login: BTreeMap::from([(crate::ids::LoginKey::default_for(kind_login), tally)]),
        },
        ..Default::default()
    }
}

fn checkpoint_fixture() -> (tempfile::TempDir, RuntimePaths, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    std::fs::create_dir(&project).expect("project");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&project), dir.path())
        .expect("runtime paths");
    runtime.ensure_dirs().expect("runtime dirs");
    (dir, runtime, project)
}

#[test]
fn checkpoint_lower_for_one_login_is_withheld_though_the_total_grew() {
    withheld_checkpoint_leaves_both_publications_untouched("claude");
}

#[test]
fn checkpoint_missing_a_published_login_is_withheld_though_the_total_grew() {
    withheld_checkpoint_leaves_both_publications_untouched("pi");
}

fn withheld_checkpoint_leaves_both_publications_untouched(kind: &str) {
    let (_dir, runtime, project) = checkpoint_fixture();
    let provider_path = runtime.shared_provider_spending_path();
    let scope_hash = SpendScope::from_roots(Some(&project), &[]).hash();
    let workspace_path = runtime.workspace_spending_path(&scope_hash);
    write_provider_spending_cache(&provider_path, &single_kind_publication(kind, 5.0));
    publish_workspace(&runtime, &scope_hash, 5.0);
    let provider_before = std::fs::read(&provider_path).expect("provider cache");
    let workspace_before = std::fs::read(&workspace_path).expect("workspace cache");

    checkpoint_one_claude_ten_codex(&runtime, &project);

    assert_eq!(
        std::fs::read(&provider_path).expect("provider cache"),
        provider_before,
        "an $11 partial below the published $5 for {kind} must not publish"
    );
    assert_eq!(
        std::fs::read(&workspace_path).expect("workspace cache"),
        workspace_before,
        "the sidecar is withheld with the provider publication"
    );
}

#[test]
fn checkpoint_at_or_above_every_published_figure_replaces_the_publication() {
    let (_dir, runtime, project) = checkpoint_fixture();
    let provider_path = runtime.shared_provider_spending_path();
    write_provider_spending_cache(&provider_path, &claude_only_publication(1.0));

    checkpoint_one_claude_ten_codex(&runtime, &project);

    let published = read_provider_spending_cache(&provider_path);
    assert_ne!(published.refreshed_at_ms, 1);
    assert_eq!(published.spending.total.year.usd, 11.0);
    assert_eq!(published.spending.by_provider["codex"].year.usd, 10.0);
}

#[test]
fn checkpoint_lower_for_the_workspace_is_withheld_though_no_fleet_figure_fell() {
    let (_dir, runtime, project) = checkpoint_fixture();
    let provider_path = runtime.shared_provider_spending_path();
    let scope_hash = SpendScope::from_roots(Some(&project), &[]).hash();
    let workspace_path = runtime.workspace_spending_path(&scope_hash);
    write_provider_spending_cache(&provider_path, &claude_only_publication(1.0));
    publish_workspace(&runtime, &scope_hash, 20.0);
    let provider_before = std::fs::read(&provider_path).expect("provider cache");
    let workspace_before = std::fs::read(&workspace_path).expect("workspace cache");

    checkpoint_one_claude_ten_codex(&runtime, &project);

    assert_eq!(
        std::fs::read(&workspace_path).expect("workspace cache"),
        workspace_before,
        "a partial scoped below the published $20 must not publish the sidecar"
    );
    assert_eq!(
        std::fs::read(&provider_path).expect("provider cache"),
        provider_before,
        "the provider publication is withheld with the sidecar"
    );
}

#[test]
fn checkpoint_ignores_a_sidecar_of_another_version_or_scope() {
    use crate::agents::spending::WORKSPACE_SPENDING_VERSION;
    for (version, other_scope) in [
        (WORKSPACE_SPENDING_VERSION - 1, false),
        (WORKSPACE_SPENDING_VERSION, true),
    ] {
        let (_dir, runtime, project) = checkpoint_fixture();
        let provider_path = runtime.shared_provider_spending_path();
        let scope_hash = SpendScope::from_roots(Some(&project), &[]).hash();
        let workspace_path = runtime.workspace_spending_path(&scope_hash);
        write_provider_spending_cache(&provider_path, &claude_only_publication(1.0));
        let mut sidecar = crate::agents::spending::WorkspaceSpendingCache {
            version,
            scope_hash: if other_scope {
                "b".repeat(64)
            } else {
                scope_hash.clone()
            },
            ..Default::default()
        };
        sidecar.tally.year.usd = 20.0;
        std::fs::write(&workspace_path, serde_json::to_vec(&sidecar).unwrap()).expect("sidecar");

        checkpoint_one_claude_ten_codex(&runtime, &project);

        assert_ne!(
            read_provider_spending_cache(&provider_path).refreshed_at_ms,
            1,
            "version {version}, other scope {other_scope}"
        );
        let published = read_workspace_spending_cache(&workspace_path);
        assert_eq!(published.scope_hash, scope_hash);
        assert!(published.is_current_version());
        assert!(published.tally.year.usd < 20.0);
    }
}

#[test]
fn checkpoint_replaces_a_publication_of_another_version() {
    let (_dir, runtime, project) = checkpoint_fixture();
    let provider_path = runtime.shared_provider_spending_path();
    let outdated = ProviderSpendingCache {
        version: PROVIDER_SPENDING_VERSION - 1,
        ..claude_only_publication(5.0)
    };
    std::fs::write(&provider_path, serde_json::to_vec(&outdated).unwrap()).expect("publication");

    checkpoint_one_claude_ten_codex(&runtime, &project);

    let published = read_provider_spending_cache(&provider_path);
    assert_eq!(published.version, PROVIDER_SPENDING_VERSION);
    assert_eq!(published.spending.total.year.usd, 11.0);
}

#[test]
fn finished_walk_lowers_the_publication() {
    let (dir, runtime, _project) = checkpoint_fixture();
    write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &claude_only_publication(5.0),
    );
    let transcript = dir.path().join("claude.jsonl");
    std::fs::write(&transcript, claude_cost_line(unix_secs_now(), 2.5, "left"))
        .expect("transcript");
    let _discovered = override_discovered_spending_files_for_test(vec![default_login_file(
        "claude",
        &transcript,
    )]);

    walk_fleet_spending(
        &mut SpendingWalker::new(),
        &runtime,
        None,
        &HeadlineSpec::default(),
        true,
    );

    assert_eq!(published_total_year_usd(&runtime), 2.5);
}

struct RebuildFixture {
    _dir: tempfile::TempDir,
    runtime: RuntimePaths,
    walker: SpendingWalker,
    home: std::path::PathBuf,
    files: Vec<super::super::SpendingFile>,
    now_secs: u64,
}

impl RebuildFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut runtime =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        runtime.spending_history =
            crate::disk::paths::SpendingHistoryPaths::under(&dir.path().join("accounts"));
        let home = dir.path().join("accounts/claude/shared");
        let project = home.join("projects/project");
        std::fs::create_dir_all(&project).unwrap();
        let now_secs = unix_secs_now();
        let ts = (now_secs / 86_400 - 20) * 86_400 + 43_200;
        std::fs::write(
            project.join("12345678-1234-4234-8234-123456789abc.jsonl"),
            claude_cost_line_in(ts, 2.0, "original", &home),
        )
        .unwrap();
        let mut walker = SpendingWalker::new();
        let files = Self::discover(&mut walker, &home, now_secs);
        let request = service_request(&runtime, None, &HeadlineSpec::default());
        let context = super::RequestContext::new(&runtime, &request);
        super::walk_fleet_spending_files(
            &mut walker,
            &context,
            super::FleetWalk::Publish,
            &mut |_| {},
            std::sync::Arc::from(files.as_slice()),
            now_secs,
        );
        Self {
            _dir: dir,
            runtime,
            walker,
            home,
            files,
            now_secs,
        }
    }

    fn discover(
        walker: &mut SpendingWalker,
        home: &std::path::Path,
        now_secs: u64,
    ) -> Vec<super::super::SpendingFile> {
        walker.discovery.force_complete_for_test();
        walker.discovery.discover(
            std::iter::once((
                crate::agents::ProviderLogin::default_for(crate::ids::AgentKind::new_unchecked(
                    "claude",
                )),
                crate::agents::definition_by_kind("claude").unwrap(),
                BTreeMap::from([(
                    "CLAUDE_CONFIG_DIR".into(),
                    home.to_string_lossy().into_owned(),
                )]),
            )),
            now_secs,
        )
    }

    fn day(&self) -> jiff::civil::Date {
        Timestamp::from_second(((self.now_secs / 86_400 - 20) * 86_400) as i64)
            .unwrap()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date()
    }

    fn pend(&mut self) {
        self.walker.cache.rebuild_days.insert(self.day());
        self.walker.cache.mark_changed();
        assert!(write_spending_cache(
            &self.runtime.shared_spending_cursor_path(),
            &self.walker.cache
        ));
    }
}

#[test]
fn scope_only_return_leaves_the_complete_reconciliation_for_a_publishing_walk() {
    let mut fixture = RebuildFixture::new();
    fixture.pend();
    let checked = fixture.walker.rebuild_checked_at;
    fixture.files = RebuildFixture::discover(&mut fixture.walker, &fixture.home, fixture.now_secs);
    let complete = fixture.walker.discovery.last_complete();
    let _discovery = override_discovered_spending_files_for_test(fixture.files.clone());
    compute_fleet_spending_with_walker(
        &mut fixture.walker,
        &fixture.runtime,
        Some(&fixture.home),
        &HeadlineSpec::default(),
    );
    assert_eq!(
        fixture.walker.rebuild_checked_at, checked,
        "a scope-only answer must not consume the cadence"
    );
    let request = service_request(&fixture.runtime, None, &HeadlineSpec::default());
    let context = super::RequestContext::new(&fixture.runtime, &request);
    super::walk_fleet_spending_files(
        &mut fixture.walker,
        &context,
        super::FleetWalk::Publish,
        &mut |_| {},
        std::sync::Arc::from(fixture.files.as_slice()),
        fixture.now_secs,
    );
    assert_eq!(
        fixture.walker.rebuild_checked_at, complete,
        "the next publishing walk must consume it"
    );
    assert_ne!(complete, checked);
}

#[test]
fn fresh_publication_derives_other_rooms_without_rediscovering() {
    let fixture = MultiRoomFixture::new(["a", "b", "c"]);
    let _discovered = override_discovered_spending_files_for_test(fixture.files.clone());
    let spec = HeadlineSpec {
        mode: SpendWindowMode::Today,
        timezone: Some(safe_local_zone(fixture.now_secs).into()),
    };
    let discoveries = &crate::testkit::WORK_COUNTERS.spending_discoveries;
    let folds = &crate::testkit::WORK_COUNTERS.spending_fleet_folds;
    let mut walker = SpendingWalker::new();
    let mut discovery_deltas = Vec::new();
    let mut fold_deltas = Vec::new();
    let mut results = Vec::new();
    for (project, runtime) in fixture.projects.iter().zip(&fixture.runtimes) {
        let before_discoveries = discoveries.load(Ordering::Relaxed);
        let before_folds = folds.load(Ordering::Relaxed);
        results.push(compute_fleet_spending_with_walker(
            &mut walker,
            runtime,
            Some(project),
            &spec,
        ));
        discovery_deltas.push(discoveries.load(Ordering::Relaxed) - before_discoveries);
        fold_deltas.push(folds.load(Ordering::Relaxed) - before_folds);
    }
    assert_eq!(
        discovery_deltas,
        vec![1, 0, 0],
        "publishing room discovers once; scope-only rooms must reuse its file list"
    );
    assert!(
        fold_deltas[0] >= 1,
        "the first room must walk: {fold_deltas:?}"
    );
    assert_eq!(
        &fold_deltas[1..],
        &[0, 0],
        "fresh rooms must derive only their slice"
    );

    let raw = read_spending_cache(&fixture.runtimes[0].shared_spending_cursor_path());
    let counted = super::super::CountedRows::new(&fixture.files, &raw);
    for ((project, runtime), result) in fixture.projects.iter().zip(&fixture.runtimes).zip(results)
    {
        let scope = SpendScope::from_roots(Some(project), &[]);
        let walked = super::super::aggregate_counted_rollups(
            &fixture.files,
            &raw,
            &counted,
            Some(&scope),
            super::super::HeadlineContext {
                user_inputs: &[],
                now_secs: fixture.now_secs,
                spec: &spec,
            },
            Default::default(),
        );
        let expected = crate::agents::spending::WorkspaceSpendingCache::from_scoped(
            &scope.hash(),
            result.provider.refreshed_at_ms,
            walked.workspace,
        );
        assert_eq!(result.workspace, expected);
        assert_eq!(
            read_workspace_spending_cache(&runtime.workspace_spending_path(&scope.hash())),
            expected,
        );
    }
}

#[test]
fn scope_only_discovers_when_walker_did_not_produce_publication() {
    let fixture = MultiRoomFixture::new(["a", "b"]);
    let _discovered = override_discovered_spending_files_for_test(fixture.files);
    let spec = HeadlineSpec::default();
    let discoveries = &crate::testkit::WORK_COUNTERS.spending_discoveries;
    let folds = &crate::testkit::WORK_COUNTERS.spending_fleet_folds;

    let mut publisher = SpendingWalker::new();
    let published = compute_fleet_spending_with_walker(
        &mut publisher,
        &fixture.runtimes[0],
        Some(&fixture.projects[0]),
        &spec,
    );

    let mut other_walker = SpendingWalker::new();
    let before_discoveries = discoveries.load(Ordering::Relaxed);
    let before_folds = folds.load(Ordering::Relaxed);
    let derived = compute_fleet_spending_with_walker(
        &mut other_walker,
        &fixture.runtimes[1],
        Some(&fixture.projects[1]),
        &spec,
    );
    assert_eq!(discoveries.load(Ordering::Relaxed) - before_discoveries, 1);
    assert_eq!(folds.load(Ordering::Relaxed) - before_folds, 0);
    assert_eq!(
        derived.provider.refreshed_at_ms,
        published.provider.refreshed_at_ms
    );
    assert!((derived.workspace.tally.year.usd - 2.25).abs() < 1e-9);

    let scope_b_hash = SpendScope::from_roots(Some(&fixture.projects[1]), &[]).hash();
    std::fs::remove_file(fixture.runtimes[1].workspace_spending_path(&scope_b_hash)).unwrap();
    let mut disk_cache = read_spending_cache(&fixture.runtimes[0].shared_spending_cursor_path());
    disk_cache
        .rebuild_days
        .insert(jiff::civil::date(2026, 1, 1));
    assert!(write_spending_cache(
        &fixture.runtimes[0].shared_spending_cursor_path(),
        &disk_cache
    ));

    let before_reload_discoveries = discoveries.load(Ordering::Relaxed);
    let before_reload_folds = folds.load(Ordering::Relaxed);
    let after_reload = compute_fleet_spending_with_walker(
        &mut publisher,
        &fixture.runtimes[1],
        Some(&fixture.projects[1]),
        &spec,
    );
    assert_eq!(
        discoveries.load(Ordering::Relaxed) - before_reload_discoveries,
        1
    );
    assert_eq!(folds.load(Ordering::Relaxed) - before_reload_folds, 0);
    assert!((after_reload.workspace.tally.year.usd - 2.25).abs() < 1e-9);
}

#[test]
fn scope_only_fallthrough_to_full_walk_discovers() {
    let fixture = MultiRoomFixture::new(["a", "b"]);
    let _discovered = override_discovered_spending_files_for_test(fixture.files);
    let spec = HeadlineSpec::default();
    let discoveries = &crate::testkit::WORK_COUNTERS.spending_discoveries;
    let folds = &crate::testkit::WORK_COUNTERS.spending_fleet_folds;

    let mut walker = SpendingWalker::new();
    let _first = compute_fleet_spending_with_walker(
        &mut walker,
        &fixture.runtimes[0],
        Some(&fixture.projects[0]),
        &spec,
    );
    walker.cache.files.clear();
    walker.cache.mark_changed();

    let before_discoveries = discoveries.load(Ordering::Relaxed);
    let before_folds = folds.load(Ordering::Relaxed);
    let second = compute_fleet_spending_with_walker(
        &mut walker,
        &fixture.runtimes[1],
        Some(&fixture.projects[1]),
        &spec,
    );
    assert_eq!(discoveries.load(Ordering::Relaxed) - before_discoveries, 1);
    assert!(folds.load(Ordering::Relaxed) - before_folds >= 1);
    assert!((second.workspace.tally.year.usd - 2.25).abs() < 1e-9);
}

#[test]
fn reused_discovery_scope_only_leaves_complete_reconciliation_for_publishing_walk() {
    let mut fixture = RebuildFixture::new();
    let checked = fixture.walker.rebuild_checked_at;
    fixture.files = RebuildFixture::discover(&mut fixture.walker, &fixture.home, fixture.now_secs);
    let complete = fixture.walker.discovery.last_complete();
    let _discovery = override_discovered_spending_files_for_test(fixture.files.clone());
    let discoveries = &crate::testkit::WORK_COUNTERS.spending_discoveries;
    let before_discoveries = discoveries.load(Ordering::Relaxed);
    compute_fleet_spending_with_walker(
        &mut fixture.walker,
        &fixture.runtime,
        Some(&fixture.home),
        &HeadlineSpec::default(),
    );
    assert_eq!(discoveries.load(Ordering::Relaxed) - before_discoveries, 0);
    assert_eq!(fixture.walker.rebuild_checked_at, checked);
    let request = service_request(&fixture.runtime, None, &HeadlineSpec::default());
    let context = super::RequestContext::new(&fixture.runtime, &request);
    super::walk_fleet_spending_files(
        &mut fixture.walker,
        &context,
        super::FleetWalk::Publish,
        &mut |_| {},
        std::sync::Arc::from(fixture.files.as_slice()),
        fixture.now_secs,
    );
    assert_eq!(fixture.walker.rebuild_checked_at, complete);
    assert_ne!(complete, checked);
}

#[test]
fn pending_rebuild_finishes_with_the_new_dollars_in_the_durable_publication() {
    let mut fixture = RebuildFixture::new();
    let ts = (fixture.now_secs / 86_400 - 20) * 86_400 + 43_200;
    std::fs::write(
        fixture
            .home
            .join("projects/project/22345678-1234-4234-8234-123456789abc.jsonl"),
        claude_cost_line_in(ts, 3.0, "restored", &fixture.home),
    )
    .unwrap();
    fixture.files = RebuildFixture::discover(&mut fixture.walker, &fixture.home, fixture.now_secs);
    fixture.pend();
    let checked = fixture.walker.rebuild_checked_at;
    let mut run = super::super::rebuild::RebuildRun::new(super::super::RebuildScope::Pending);
    let request = service_request(&fixture.runtime, None, &HeadlineSpec::default());
    let context = super::RequestContext::new(&fixture.runtime, &request);
    let result = super::walk_fleet_spending_files(
        &mut fixture.walker,
        &context,
        super::FleetWalk::Rebuild(&mut run),
        &mut |_| {},
        std::sync::Arc::from(fixture.files.as_slice()),
        fixture.now_secs,
    );
    assert_eq!(run.report.unwrap().rebuilt.len(), 1);
    assert_eq!(result.provider.spending.total.year.usd, 5.0);
    assert_eq!(
        read_provider_spending_cache(&fixture.runtime.shared_provider_spending_path())
            .spending
            .total
            .year
            .usd,
        5.0
    );
    assert!(
        read_spending_cache(&fixture.runtime.shared_spending_cursor_path())
            .rebuild_days
            .is_empty()
    );
    assert_eq!(
        fixture.walker.rebuild_checked_at, checked,
        "a rebuild must not request another helper"
    );
}
