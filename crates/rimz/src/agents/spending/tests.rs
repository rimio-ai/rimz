use super::*;

use std::collections::BTreeMap;
use std::io::Write as _;

use tempfile::TempDir;

const NOW_SECS: u64 = 1_750_000_000;

fn spending_file(adapter: &'static AgentDefinition, path: PathBuf) -> SpendingFile {
    SpendingFile {
        adapter,
        login: LoginKey::default_for(crate::ids::AgentKind::new_unchecked(adapter.spec().kind)),
        path,
    }
}

fn claude_adapter() -> &'static AgentDefinition {
    crate::agents::definition_by_kind("claude").unwrap()
}

fn codex_adapter() -> &'static AgentDefinition {
    crate::agents::definition_by_kind("codex").unwrap()
}

fn opencode_adapter() -> &'static AgentDefinition {
    crate::agents::definition_by_kind("opencode").unwrap()
}

fn compute_spending(
    files: &[SpendingFile],
    cache: &mut SpendingDiskCache,
    prices: &PriceBook,
    now_secs: u64,
) -> Spending {
    compute_spending_with_origins(files, cache, prices, now_secs, &HashMap::new())
}

fn compute_spending_with_origins(
    files: &[SpendingFile],
    cache: &mut SpendingDiskCache,
    prices: &PriceBook,
    now_secs: u64,
    origin_overrides: &HashMap<PathBuf, PathBuf>,
) -> Spending {
    let spec = HeadlineSpec::default();
    compute_spending_with_origins_and_scope(
        files,
        cache,
        prices,
        now_secs,
        origin_overrides,
        None,
        &spec,
    )
    .0
}

fn compute_spending_with_origins_and_scope(
    files: &[SpendingFile],
    cache: &mut SpendingDiskCache,
    prices: &PriceBook,
    now_secs: u64,
    origin_overrides: &HashMap<PathBuf, PathBuf>,
    scope: Option<&SpendScope>,
    spec: &HeadlineSpec,
) -> (Spending, SpendTally) {
    let mut tick = |_: &SpendingDiskCache, _: SpendProgress| {};
    let mut on_jobs_scheduled = |_: &WalkStats| {};
    let mut stats = WalkStats::default();
    refresh_spending_cache(
        files,
        cache,
        prices,
        now_secs,
        origin_overrides,
        &mut stats,
        &mut RefreshCallbacks {
            on_jobs_scheduled: &mut on_jobs_scheduled,
            tick: &mut tick,
            before_compact: &mut |_, _, _, _| {},
        },
    );
    let counted = CountedRows::new(files, cache);
    let user_inputs = user_inputs_from_cache(files, cache);
    let aggregate = aggregate_counted_rollups(
        files,
        cache,
        &counted,
        scope,
        HeadlineContext {
            user_inputs: &user_inputs,
            now_secs,
            spec,
        },
        Default::default(),
    );
    if let Some(scope) = scope.filter(|scope| !scope.is_empty()) {
        let scoped = compute_scoped_spending(files, cache, &user_inputs, scope, now_secs, spec);
        assert_eq!(format!("{:?}", aggregate.workspace), format!("{scoped:?}"));
    }
    (aggregate.spending, aggregate.workspace.tally)
}

fn aggregate_spending(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    counted: &CountedRows,
    now_secs: u64,
    spec: &HeadlineSpec,
) -> Spending {
    let user_inputs = user_inputs_from_cache(files, cache);
    aggregate_spending_with_user_inputs(files, cache, counted, &user_inputs, now_secs, spec)
}

fn aggregate_spending_with_user_inputs(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    counted: &CountedRows,
    user_inputs: &[user_input::UserInputRecord],
    now_secs: u64,
    spec: &HeadlineSpec,
) -> Spending {
    aggregate_counted_rollups(
        files,
        cache,
        counted,
        None,
        HeadlineContext {
            user_inputs,
            now_secs,
            spec,
        },
        Default::default(),
    )
    .spending
}

fn user_inputs_from_cache(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
) -> Vec<user_input::UserInputRecord> {
    let counted = CountedRows::new(files, cache);
    aggregate::indexed_counted_entries(files, cache, &counted.winners)
        .into_iter()
        .filter_map(|counted| {
            Some(user_input::UserInputRecord {
                at: jiff::Timestamp::from_second(i64::try_from(counted.entry.ts_secs).ok()?)
                    .ok()?,
                kind: crate::ids::AgentKind::new_unchecked(counted.kind),
                origin: counted.origin.map(Path::to_path_buf),
            })
        })
        .collect()
}

fn compute_daily_spend(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
) -> BTreeMap<i64, DaySpend> {
    let counted = CountedRows::new(files, cache);
    let user_inputs = user_inputs_from_cache(files, cache);
    aggregate_counted_rollups(
        files,
        cache,
        &counted,
        None,
        HeadlineContext {
            user_inputs: &user_inputs,
            now_secs: NOW_SECS,
            spec: &HeadlineSpec {
                timezone: Some("UTC".to_owned()),
                ..Default::default()
            },
        },
        HistoryContext {
            roles: Some(&Default::default()),
            ..Default::default()
        },
    )
    .days
}

fn compute_model_breakdown(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    now_secs: u64,
) -> BTreeMap<String, SpendTally> {
    let counted = CountedRows::new(files, cache);
    let user_inputs = user_inputs_from_cache(files, cache);
    aggregate_counted_rollups(
        files,
        cache,
        &counted,
        None,
        HeadlineContext {
            user_inputs: &user_inputs,
            now_secs,
            spec: &HeadlineSpec::default(),
        },
        HistoryContext {
            roles: Some(&Default::default()),
            ..Default::default()
        },
    )
    .models
    .into_iter()
    .map(|(id, model)| (id, model.tally))
    .collect()
}

pub(super) fn roll_up_history(
    roles: &session_roles::RoleIndex,
    now_secs: u64,
    spec: &HeadlineSpec,
) -> SpendingWalkResult {
    let cache = SpendingDiskCache::default();
    aggregate_counted_rollups(
        &[],
        &cache,
        &CountedRows::new(&[], &cache),
        None,
        HeadlineContext {
            user_inputs: &[],
            now_secs,
            spec,
        },
        HistoryContext {
            roles: Some(roles),
            ..Default::default()
        },
    )
}

fn compute_scoped_tally(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    scope: &SpendScope,
    now_secs: u64,
    spec: &HeadlineSpec,
) -> SpendTally {
    let user_inputs = user_inputs_from_cache(files, cache);
    compute_scoped_spending_checked(files, cache, &user_inputs, scope, now_secs, spec).tally
}

fn compute_scoped_spending(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    user_inputs: &[user_input::UserInputRecord],
    scope: &SpendScope,
    now_secs: u64,
    spec: &HeadlineSpec,
) -> ScopedSpending {
    if scope.is_empty() {
        return ScopedSpending::default();
    }
    aggregate_scoped_locations(
        files,
        cache,
        &CountedRows::new(files, cache),
        scope,
        HeadlineContext {
            user_inputs,
            now_secs,
            spec,
        },
    )
    .scoped
}

pub(super) fn compute_scoped_spending_checked(
    files: &[SpendingFile],
    cache: &SpendingDiskCache,
    user_inputs: &[user_input::UserInputRecord],
    scope: &SpendScope,
    now_secs: u64,
    spec: &HeadlineSpec,
) -> ScopedSpending {
    let scoped = compute_scoped_spending(files, cache, user_inputs, scope, now_secs, spec);
    if scope.is_empty() {
        return scoped;
    }
    let counted = CountedRows::new(files, cache);
    let walked = aggregate_counted_rollups(
        files,
        cache,
        &counted,
        Some(scope),
        HeadlineContext {
            user_inputs,
            now_secs,
            spec,
        },
        Default::default(),
    )
    .workspace;
    assert_eq!(format!("{scoped:?}"), format!("{walked:?}"));
    scoped
}

macro_rules! walk_spending {
    ($walker:expr, $cache_path:expr, $files:expr, $prices:expr, $now_secs:expr, $observer:expr) => {{
        let prices = $prices;
        let origin_overrides = HashMap::new();
        let user_inputs = Vec::new();
        let spec = HeadlineSpec::default();
        let req = WalkRequest {
            history: &crate::disk::paths::SpendingHistoryPaths::under(
                ($cache_path).parent().unwrap(),
            ),
            files: $files,
            prices: &prices,
            now_secs: $now_secs,
            origin_overrides: &origin_overrides,
            user_inputs: &user_inputs,
            scope: None,
            spec: &spec,
        };
        $walker.walk($cache_path, &req, $observer)
    }};
}

fn compute_total(files: &[PathBuf], cache: &mut SpendingDiskCache) -> SpendTally {
    let tagged: Vec<SpendingFile> = files
        .iter()
        .map(|file| spending_file(claude_adapter(), file.clone()))
        .collect();
    compute_spending(&tagged, cache, &PriceBook::default(), NOW_SECS).total
}

fn model_tally(tokens: u64, usd: f64, input: u64, output: u64, cache_read: u64) -> SpendTally {
    SpendTally {
        year: SpendWindow {
            usd,
            tokens,
            input,
            output,
            cache_read,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn iso_at(secs: u64) -> String {
    let date = utc_date(secs);
    let tod = secs % 86_400;
    format!(
        "{date}T{:02}:{:02}:{:02}.000Z",
        tod / 3_600,
        (tod % 3_600) / 60,
        tod % 60
    )
}

fn claude_line_ts(ts: &str, cost: f64, msg_id: &str, req_id: &str) -> String {
    format!(
        r#"{{"timestamp":"{ts}","costUSD":{cost},"requestId":"{req_id}","message":{{"id":"{msg_id}","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
    )
}

fn claude_line_ts_in(ts: &str, cost: f64, msg_id: &str, req_id: &str, cwd: &Path) -> String {
    format!(
        r#"{{"timestamp":"{ts}","cwd":"{}","costUSD":{cost},"requestId":"{req_id}","message":{{"id":"{msg_id}","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#,
        cwd.display()
    )
}

fn claude_line(date: &str, cost: f64, msg_id: &str, req_id: &str) -> String {
    claude_line_ts(&format!("{date}T15:00:00.000Z"), cost, msg_id, req_id)
}

fn claude_line_ago(secs_ago: u64, cost: f64, msg_id: &str, req_id: &str) -> String {
    claude_line_ts(
        &iso_at(NOW_SECS.saturating_sub(secs_ago)),
        cost,
        msg_id,
        req_id,
    )
}

fn claude_sidechain_line(date: &str, cost: f64, msg_id: &str, req_id: &str) -> String {
    format!(
        r#"{{"timestamp":"{date}T15:00:00.000Z","costUSD":{cost},"requestId":"{req_id}","isSidechain":true,"message":{{"id":"{msg_id}","usage":{{"input_tokens":50000,"output_tokens":5}}}}}}"#
    )
}

fn write_jsonl(dir: &Path, filename: &str, lines: &[&str]) -> PathBuf {
    let path = dir.join(filename);
    let mut f = std::fs::File::create(&path).unwrap();
    for line in lines {
        writeln!(f, "{line}").unwrap();
    }
    path
}

fn append_line(path: &Path, line: &str) {
    let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(f, "{line}").unwrap();
}

fn set_file_mtime(path: &Path, secs: u64) {
    set_file_mtime_nanos(path, secs, 0);
}

fn set_file_mtime_nanos(path: &Path, secs: u64, nanos: u32) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::new(secs, nanos))
        .unwrap();
}

fn codex_total_line(date: &str, input: u64, output: u64) -> String {
    format!(
        r#"{{"type":"event_msg","timestamp":"{date}T15:00:00.000Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{input},"output_tokens":{output}}}}}}}}}"#
    )
}

fn codex_token_line(date: &str, input: u64, cached: u64, output: u64) -> String {
    format!(
        r#"{{"type":"event_msg","timestamp":"{date}T15:00:00.000Z","payload":{{"type":"token_count","info":{{"last_token_usage":{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output}}}}}}}}}"#
    )
}

fn write_codex(dir: &Path, lines: &[&str]) -> PathBuf {
    let sessions = dir.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    write_jsonl(&sessions, "sess.jsonl", lines)
}

fn gpt4o_book() -> PriceBook {
    PriceBook::from_litellm_json(
        r#"{"gpt-4o": {"input_cost_per_token": 1e-6, "output_cost_per_token": 2e-6,
                           "cache_read_input_token_cost": 1e-7}}"#,
    )
}

fn cached_entry(ts_secs: u64, cost_usd: f64, thread_id: &str) -> CachedEntry {
    CachedEntry {
        ts_secs,
        cost_usd,
        input: 10,
        output: 5,
        cache_write: 0,
        cache_read: 0,
        tool_calls: Default::default(),
        message_id: None,
        request_id: None,
        dedup_key: None,
        thread_id: Some(thread_id.into()),
        is_sidechain: false,
        has_speed: false,
        fast: false,
        model: None,
        rolled: false,
        timing: None,
    }
}

fn cached_file(path: &Path, entries: Vec<CachedEntry>) -> (String, FileCacheEntry) {
    let mut stat = crate::agents::TranscriptStat::from_path(path).unwrap_or_default();
    let mtime_secs = entries
        .iter()
        .map(|entry| entry.ts_secs)
        .max()
        .map_or(stat.newest_mtime_secs(), |entry_mtime| {
            stat.newest_mtime_secs().max(entry_mtime)
        });
    stat.mtime_secs = i64::try_from(mtime_secs).unwrap_or(i64::MAX);
    (
        path.to_string_lossy().into_owned(),
        FileCacheEntry {
            stat,
            cursor: SpendCursor::default(),
            origin_path: None,
            entries,
            unknown_models: BTreeMap::new(),
        },
    )
}

fn cached_file_with_origin(
    path: &Path,
    origin: &Path,
    entries: Vec<CachedEntry>,
) -> (String, FileCacheEntry) {
    let (key, mut file) = cached_file(path, entries);
    file.origin_path = Some(origin.to_path_buf());
    (key, file)
}

#[test]
fn session_token_totals_sum_and_scope_fresh_tokens() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("opencode.db");
    let conn = crate::testkit::opencode::OpenCodeDb::new(&path, false, false);
    for (id, session_id, input, output) in [
        ("msg-1", "sess-1", 100, 20),
        ("msg-2", "sess-2", 900, 90),
        ("msg-3", "sess-1", 50, 10),
    ] {
        let data = format!(
            r#"{{"cost":0.10,"model":{{"id":"gpt","providerID":"openai"}},"time":{{"created":1780394400000}},"tokens":{{"input":{input},"output":{output},"cache":{{"read":80,"write":40}}}}}}"#
        );
        conn.message(id, session_id, "assistant", 1_780_394_400_000, &data);
    }
    drop(conn);
    let parsed = opencode_adapter().parse_spend(&path, None, &PriceBook::default());

    assert_eq!(
        session_token_totals(&parsed.entries, "sess-1"),
        Some(SessionTokenTotals {
            input: 150,
            output: 30,
        })
    );
    assert_eq!(session_token_totals(&parsed.entries, " "), None);
}

#[test]
fn session_entries_dedup_exact_keys_and_sidechain_replays_in_file_order() {
    let mut first = cached_entry(100, 1.0, "sess-1");
    first.message_id = Some("msg-a".into());
    first.request_id = Some("req-a".into());
    let mut richer = first.clone();
    richer.ts_secs = 101;
    richer.cost_usd = 2.0;
    richer.input = 20;
    let mut sidechain = first.clone();
    sidechain.ts_secs = 102;
    sidechain.request_id = Some("req-sidechain".into());
    sidechain.is_sidechain = true;
    sidechain.input = 50_000;
    let mut second = cached_entry(103, 3.0, "sess-1");
    second.message_id = Some("msg-b".into());
    second.request_id = Some("req-b".into());
    let entries = vec![first, richer, sidechain, second];

    let counted = session_entries(&entries, "sess-1");

    assert_eq!(counted, vec![&entries[1], &entries[3]]);
    assert_eq!(
        session_cost_from_entries(&entries, "sess-1")
            .unwrap()
            .total_cost_usd,
        Some(5.0)
    );

    let mut other_session = entries[1].clone();
    other_session.thread_id = Some("sess-2".into());
    other_session.input = 100;
    let mut selected = entries[0].clone();
    selected.input = 15;
    let scoped = vec![other_session, selected];
    assert_eq!(session_entries(&scoped, "sess-1"), vec![&scoped[1]]);

    let dir = TempDir::new().unwrap();
    let line = claude_line_ts("2026-01-01T10:00:00.000Z", 1.0, "msg-a", "req-a");
    let path = write_jsonl(dir.path(), "session.jsonl", &[&line, &line]);
    let parsed = claude_adapter().parse_spend(&path, None, &PriceBook::default());
    assert_eq!(
        session_token_totals(&parsed.entries, "sess-1"),
        Some(SessionTokenTotals {
            input: 10,
            output: 5,
        })
    );
}

/// A file that cannot be read makes no progress: the resume offset holds and no
/// entries appear. An adapter that also carries cross-line state keeps it, so
/// the next pass resumes its fold instead of restarting it from a default at an
/// offset already past the lines that produced it.
#[test]
fn an_unreadable_transcript_makes_no_progress() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("gone.jsonl");
    let resume = SpendCursor::with_state(512, &serde_json::json!({"cwd": "/work"}));

    for kind in ["claude", "codex", "pi", "copilot", "kimi", "grok"] {
        let adapter = crate::agents::definition_by_kind(kind).unwrap();
        let parsed = adapter.parse_spend(&missing, Some(&resume), &PriceBook::default());
        assert!(
            parsed.entries.is_empty(),
            "{kind} invented entries for a missing file"
        );
        assert_eq!(
            parsed.cursor.offset, resume.offset,
            "{kind} moved its resume offset on an unreadable file"
        );
    }

    // Grok folds no cross-line state, so an absent state is its to report; the
    // rest must carry it forward.
    for kind in ["claude", "codex", "pi", "copilot", "kimi"] {
        let adapter = crate::agents::definition_by_kind(kind).unwrap();
        let parsed = adapter.parse_spend(&missing, Some(&resume), &PriceBook::default());
        assert!(
            parsed.cursor.state().is_some(),
            "{kind} dropped its resume state on an unreadable file"
        );
    }
}

fn sample_spending() -> Spending {
    let mut spending = Spending::default();
    spending.total.headline.usd = 1.25;
    spending.total.headline.tokens = 4_200;
    spending
        .by_provider
        .insert("claude".into(), spending.total.clone());
    spending
}

mod aggregation;
mod cache_wire;
mod closed_days;
mod compaction;
mod discovery;
mod published_cache;
mod rebuild;
mod scoped_pin;
mod walk_cache;
