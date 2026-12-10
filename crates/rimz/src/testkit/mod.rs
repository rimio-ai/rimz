//! Test and benchmark fixtures for external targets.
//!
//! This module is behind the `testkit` feature so synthetic fleet builders stay
//! out of the shipped binary while integration tests and benches can share the
//! same event and pane shapes.

pub mod host_pass;
pub mod opencode;
pub mod sandbox;

pub use crate::disk::atomic::testkit::fsync_count;
pub use crate::disk::parse_cache::testkit::read_counts as parse_cache_read_counts;
pub use crate::proc::testkit::spawn_count;
pub use crate::sidebar_pane::app::{HiddenViewSweep, start_hidden_view_sweep};
pub use crate::store::event_log::testkit::{bytes_read, bytes_read_under, bytes_written};
pub use crate::store::run::testkit::record_reads as run_record_reads;
pub use crate::store::sidecar::testkit::read_counts as sidecar_read_counts;
pub use crate::store::snapshot::fold_testkit::{
    carryover_bytes_parsed, fold_row_copies, rollup_rows_materialized,
};

/// Exercise stamped reads against real files without exporting the disk cache.
pub fn read_cached_json(
    path: &std::path::Path,
) -> std::io::Result<Option<std::sync::Arc<serde_json::Value>>> {
    thread_local! {
        static CACHE: crate::disk::parse_cache::KeyedParseCache<serde_json::Value> =
            crate::disk::parse_cache::KeyedParseCache::default();
    }
    CACHE.with(|cache| cache.read_json(path))
}

/// Exercise the private park projection with explicit configuration.
pub fn park_demotion(
    store: &crate::Store,
    config: &crate::config::MachineConfig,
    agents: &[crate::agents::AgentState],
) -> crate::agents::ParkDemotion {
    crate::harness::auto_continue::park_demotion(
        Some(store),
        store.paths(),
        store.runtime_paths(),
        config,
        agents,
        &[],
        jiff::Timestamp::now(),
    )
}

/// Exercise live auto-continue with explicit configuration and snapshot time.
pub fn resume_parked(
    store: &crate::Store,
    config: &crate::config::MachineConfig,
    snapshot: &crate::store::snapshot::SidebarSnapshot,
) {
    let logins =
        crate::agents::RoomLoginSet::resolve(&store.paths().workspace_record, None, config)
            .with_agents(&snapshot.agents);
    let messages = crate::harness::auto_continue::read_resume_messages(
        Some(store),
        &config.resume,
        snapshot.resume_outcomes.as_deref().unwrap_or_default(),
    );
    crate::harness::auto_continue::resume_parked(
        |_| false,
        snapshot,
        store.runtime_paths(),
        &logins,
        &config.resume,
        &messages,
    );
}

/// Process-wide work measured at snapshot, configuration, worktree-marker, and spending-fold
/// boundaries.
#[derive(Default)]
pub struct WorkCounters {
    pub snapshot_assemblies: std::sync::atomic::AtomicU64,
    pub snapshot_publishes: std::sync::atomic::AtomicU64,
    pub rollup_bytes_parsed: std::sync::atomic::AtomicU64,
    pub latest_bytes_parsed: std::sync::atomic::AtomicU64,
    pub machine_config_loads: std::sync::atomic::AtomicU64,
    pub marker_reads: std::sync::atomic::AtomicU64,
    pub spending_fleet_folds: std::sync::atomic::AtomicU64,
}

/// Shared across threads; the binary's work log reads all but `spending_fleet_folds` on return
/// from main.
pub static WORK_COUNTERS: std::sync::LazyLock<WorkCounters> =
    std::sync::LazyLock::new(WorkCounters::default);

/// Stop a test subprocess at an I/O boundary until its controller releases it.
pub fn rendezvous(env: &str) {
    use std::io::Read as _;
    use std::os::unix::net::UnixStream;

    let Some(path) = std::env::var_os(env) else {
        return;
    };
    let mut stream = UnixStream::connect(path).expect("test rendezvous socket");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .expect("test rendezvous deadline");
    stream
        .read_exact(&mut [0])
        .expect("test rendezvous release");
}

/// Constants shared with the real ttyd pixel layer, serialized for its Node harness.
pub fn pixel_layer_config_json() -> String {
    serde_json::json!({
        "protocol": crate::web::TTYD_PIXEL_PROTOCOL,
        "placeholder": u32::from(crate::pixel_wire::PLACEHOLDER),
        "diacritics": &crate::pixel_wire::ROW_COLUMN_DIACRITICS[..],
    })
    .to_string()
}

/// Benchmark one workspace derivation from an already-warm spending walker.
pub fn spending_scope_from_warm_walker(
    walker: &mut crate::agents::spending::SpendingWalker,
    cache_path: &std::path::Path,
    files: &[crate::agents::spending::SpendingFile],
    scope: &crate::agents::spending::SpendScope,
    now_secs: u64,
    spec: &crate::agents::spending::HeadlineSpec,
) -> crate::agents::spending::ScopedSpending {
    walker
        .scoped_from_cache(cache_path, files, &[], scope, now_secs, spec)
        .scoped
}

/// Minimal idle [`crate::agents::AgentState`] for fixtures: identity + clocks, everything else
/// absent.
pub fn agent_state(kind: &str, agent_id: &str, at: jiff::Timestamp) -> crate::agents::AgentState {
    crate::agents::AgentState::seed(
        crate::ids::AgentKind::new_unchecked(kind),
        crate::ids::AgentSessionId::from(agent_id),
        crate::agents::AgentStatus::Idle,
        at,
    )
}

/// The checkout a launch of `agent` stamps its lane at: an empty-dir row's
/// displaced checkout, else its worktree.
fn lane_checkout(agent: &crate::agents::AgentState) -> String {
    agent
        .checkout
        .clone()
        .or_else(|| agent.worktree_path.clone())
        .unwrap_or_default()
}

/// Put `agent` in its own worktree lane at its checkout, named after the
/// checkout's directory.
pub fn set_own_lane(agent: &mut crate::agents::AgentState) {
    let path = lane_checkout(agent);
    agent.lane = Some(crate::ids::Lane::own(crate::ids::LaneHome::Worktree, path));
}

/// Put `agent` in trunk's own lane `root` at its checkout.
pub fn set_trunk(agent: &mut crate::agents::AgentState) {
    let path = lane_checkout(agent);
    agent.lane = Some(crate::ids::Lane::own(crate::ids::LaneHome::Trunk, path));
    agent.root_lane = true;
}

/// Put `agent` in the named lane `name`, homed at its own lane, or at its
/// checkout as a worktree when it has none, and stamp `name` as its channel.
pub fn set_lane(agent: &mut crate::agents::AgentState, name: &str) {
    if agent.lane.is_none() {
        set_own_lane(agent);
    }
    let own = agent.lane.take().map(|lane| lane.own_lane());
    agent.lane = own.map(|lane| lane.named(name.parse().expect("fixture lane name")));
    agent.channel = Some(name.to_owned());
    agent.root_lane = false;
}

/// [`set_lane`] by value.
pub fn in_lane(mut agent: crate::agents::AgentState, name: &str) -> crate::agents::AgentState {
    set_lane(&mut agent, name);
    agent
}

/// Provider-local changed-session fixture used only by allocation/time benches.
pub struct ChangedSessionRefreshFixture {
    adapter: &'static crate::agents::AgentDefinition,
    session_id: String,
    transcript: std::path::PathBuf,
    pricing: std::path::PathBuf,
    login_env: Option<std::collections::BTreeMap<String, String>>,
}

impl ChangedSessionRefreshFixture {
    pub fn refresh(&self) -> Option<crate::agents::LocalContextRefresh> {
        let transcript = self.transcript.to_str()?;
        let ambient;
        let login_env = match &self.login_env {
            Some(env) => env,
            None => {
                ambient = crate::agents::ambient_env();
                &ambient
            }
        };
        let ctx = crate::agents::LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env,
            agent_id: &self.session_id,
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: Some(transcript),
            prior_transcript_path: Some(transcript),
            prior_transcript_stat: None,
            prior_spend_fold: None,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: &self.pricing,
        };
        self.adapter
            .local_context_refresh(crate::agents::RefreshTrigger::Watch, &ctx)
    }
}

pub fn changed_kimi_session_fixture(
    root: &std::path::Path,
    records: usize,
) -> ChangedSessionRefreshFixture {
    let transcript = root.join("kimi/sessions/wd/s1/agents/main/wire.jsonl");
    std::fs::create_dir_all(transcript.parent().expect("fixture parent")).expect("fixture dirs");
    let mut body = String::from("{\"type\":\"metadata\",\"protocol_version\":\"1.4\"}\n");
    for index in 0..records {
        body.push_str(&format!(
            "{{\"type\":\"usage.record\",\"time\":{},\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"turn\",\"usage\":{{\"inputOther\":1000,\"output\":100}}}}\n",
            1_770_000_000_000_u64 + index as u64
        ));
    }
    std::fs::write(&transcript, body).expect("Kimi fixture");
    ChangedSessionRefreshFixture {
        adapter: crate::agents::find_definition("kimi")
            .expect("Kimi fixture adapter is registered"),
        session_id: "s1".to_owned(),
        transcript,
        pricing: root.join("prices.json"),
        login_env: None,
    }
}

pub fn changed_grok_session_fixture(
    root: &std::path::Path,
    records: usize,
) -> ChangedSessionRefreshFixture {
    let grok_home = root.join("grok");
    let agent_host = grok_home.join("agent-host");
    let transcript = agent_host.join("projects/work/agent-transcripts/s1/s1.jsonl");
    let session_dir = agent_host.join("sessions/s1");
    std::fs::create_dir_all(transcript.parent().expect("fixture parent")).expect("fixture dirs");
    std::fs::create_dir_all(&session_dir).expect("session fixture dir");

    let mut body = String::new();
    let mut turns = Vec::with_capacity(records);
    for index in 0..records {
        body.push_str(
            &serde_json::json!({
                "role": "user",
                "message": {
                    "content": [{
                        "type": "text",
                        "text": format!("<timestamp>2026-12-01T15:10:{:02}Z</timestamp>\n<user_query>\nprompt {index}\n</user_query>", index % 60)
                    }]
                }
            })
            .to_string(),
        );
        body.push('\n');
        body.push_str(
            &serde_json::json!({
                "role": "assistant",
                "message": {
                    "content": [{ "type": "text", "text": format!("done {index}") }]
                }
            })
            .to_string(),
        );
        body.push('\n');
        turns.push(serde_json::json!({
            "turnNumber": index + 1,
            "endedAt": "2026-12-01T15:11:27Z",
            "turnId": format!("t{index}"),
            "inputTokens": 1000,
            "outputTokens": 100,
            "cachedReadTokens": 300,
            "cacheCreationTokens": 0,
            "reasoningTokens": 20,
            "totalTokens": 1100,
            "modelCalls": 1,
            "turnCount": 1,
            "costUsdTicks": 10_000_000,
            "primaryModelId": "grok-4.7",
            "modelUsage": {
                "grok-4.7": {
                    "inputTokens": 1000,
                    "outputTokens": 100,
                    "cachedReadTokens": 300,
                    "cacheCreationTokens": 0,
                    "reasoningTokens": 20,
                    "totalTokens": 1100,
                    "modelCalls": 1
                }
            }
        }));
    }
    std::fs::write(&transcript, body).expect("Grok transcript fixture");
    std::fs::write(
        session_dir.join("meta.json"),
        serde_json::json!({
            "schemaVersion": 1,
            "sessionId": "s1",
            "title": "Bench session",
            "workspacePaths": ["/work"],
            "createdAtMs": 1_770_000_000_000_u64,
            "updatedAtMs": 1_770_000_001_000_u64,
            "isArchived": false
        })
        .to_string(),
    )
    .expect("Grok meta fixture");
    std::fs::write(session_dir.join("grok-session-model"), "grok-4.7\n")
        .expect("Grok model fixture");
    std::fs::write(session_dir.join("grok-session-effort"), "grok-4.7\nhigh\n")
        .expect("Grok effort fixture");
    std::fs::write(
        session_dir.join("usage.json"),
        serde_json::json!({
            "sessionId": "s1",
            "updatedAt": "2026-12-01T15:11:27Z",
            "turns": turns,
        })
        .to_string(),
    )
    .expect("Grok usage fixture");
    ChangedSessionRefreshFixture {
        adapter: crate::agents::find_definition("grok")
            .expect("Grok fixture adapter is registered"),
        session_id: "s1".to_owned(),
        transcript,
        pricing: root.join("prices.json"),
        login_env: Some(std::collections::BTreeMap::from([(
            "GROK_HOME".to_owned(),
            grok_home.to_string_lossy().into_owned(),
        )])),
    }
}

pub fn changed_droid_session_fixture(
    root: &std::path::Path,
    records: usize,
) -> ChangedSessionRefreshFixture {
    let transcript = root.join("droid/s1.jsonl");
    std::fs::create_dir_all(transcript.parent().expect("fixture parent")).expect("fixture dirs");
    let mut body = format!(
        "{{\"type\":\"session_start\",\"version\":2,\"cwd\":{}}}\n",
        serde_json::to_string(&root.to_string_lossy()).expect("cwd")
    );
    for index in 0..records {
        body.push_str(&format!(
            "{{\"type\":\"message\",\"id\":\"m{index}\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"done\"}}],\"modelId\":\"gpt-5\"}}}}\n"
        ));
    }
    std::fs::write(&transcript, body).expect("Droid fixture");
    std::fs::write(
        transcript.with_file_name("s1.settings.json"),
        format!(
            "{{\"model\":\"gpt-5\",\"tokenUsage\":{{\"inputTokens\":{},\"outputTokens\":{}}}}}",
            records.saturating_mul(1000),
            records.saturating_mul(100)
        ),
    )
    .expect("Droid settings fixture");
    ChangedSessionRefreshFixture {
        adapter: crate::agents::find_definition("droid")
            .expect("Droid fixture adapter is registered"),
        session_id: "s1".to_owned(),
        transcript,
        pricing: root.join("prices.json"),
        login_env: None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostProjectionPass {
    pub observations: usize,
    pub published: bool,
}

pub struct AntigravityHostProjectionFixture {
    state: crate::disk::paths::StatePaths,
    runtime: crate::disk::paths::RuntimePaths,
    snapshot: crate::store::snapshot::SidebarSnapshot,
    panes: Vec<crate::pane::PaneRef>,
    machine: crate::config::MachineConfig,
    last_published:
        std::cell::RefCell<Option<crate::sidebar::agent_projection::AgentProjectionPublication>>,
    active_transcript: std::path::PathBuf,
    active_step: std::cell::Cell<u64>,
    base_timestamp: jiff::Timestamp,
}

impl AntigravityHostProjectionFixture {
    pub fn run_pass(&self) -> HostProjectionPass {
        let mut last_published = self.last_published.borrow_mut();
        crate::sidebar::agent_projection::run_host_projection_pass(
            &self.snapshot,
            &self.panes,
            &self.state,
            &self.runtime,
            fleet::SESSION_NAME,
            &self.machine,
            &mut last_published,
        )
        .expect("antigravity host projection pass")
    }

    pub fn advance_active_transcript(&self) {
        use std::io::Write as _;

        let tick = self.active_step.get() + 1;
        self.active_step.set(tick);
        let at = self
            .base_timestamp
            .checked_add(jiff::SignedDuration::from_secs(
                i64::try_from(tick).expect("bench tick fits i64"),
            ))
            .expect("bench timestamp");
        let line = format!(
            "{{\"step_index\":{},\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{at}\",\"content\":\"step {tick}\",\"tool_calls\":[{{\"name\":\"run_command\",\"args\":{{}}}}],\"model\":\"gemini-4-neon-high\",\"input_tokens\":1200,\"cache_read_tokens\":300,\"output_tokens\":34}}\n",
            3 + tick,
        );
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.active_transcript)
            .expect("open active Antigravity transcript");
        file.write_all(line.as_bytes())
            .expect("append active Antigravity transcript");
    }
}

const ANTIGRAVITY_BENCH_CONVERSATIONS: usize = 1_000;
const ANTIGRAVITY_BENCH_WORKSPACES: usize = 14;
const ANTIGRAVITY_BENCH_ROOT_PANES: usize = 10;
const ANTIGRAVITY_BENCH_LIVE_ROWS: usize = 17;
const ANTIGRAVITY_BENCH_INDEX_ARCHIVED_KEYS: usize = 180;

fn antigravity_bench_conversation_id(index: usize) -> String {
    format!("00000000-0000-4000-8000-{index:012x}")
}

fn antigravity_bench_transcript_path(home: &std::path::Path, id: &str) -> std::path::PathBuf {
    home.join("brain")
        .join(id)
        .join(".system_generated/logs/transcript_full.jsonl")
}

fn write_antigravity_bench_transcript(
    path: &std::path::Path,
    index: usize,
    base: jiff::Timestamp,
    active_running: bool,
) {
    let checkpoint_at = base
        .checked_add(jiff::SignedDuration::from_secs(1))
        .expect("checkpoint timestamp");
    let tool_calls = if active_running {
        r#","tool_calls":[{"name":"run_command","args":{}}]"#
    } else {
        ""
    };
    let body = format!(
        concat!(
            "{{\"step_index\":0,\"source\":\"USER_EXPLICIT\",\"type\":\"USER_INPUT\",\"status\":\"DONE\",\"created_at\":\"{base}\",\"content\":\"Inspect the repository and verify the workspace state for conversation {index:04}\"}}\n",
            "{{\"step_index\":1,\"source\":\"SYSTEM\",\"type\":\"CONVERSATION_HISTORY\",\"status\":\"DONE\",\"created_at\":\"{base}\"}}\n",
            "{{\"step_index\":2,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"{base}\",\"content\":\"done\"{tool_calls},\"model\":\"gemini-4-neon-high\",\"input_tokens\":1200,\"cache_read_tokens\":300,\"output_tokens\":34}}\n",
            "{{\"step_index\":3,\"source\":\"SYSTEM\",\"type\":\"CHECKPOINT\",\"status\":\"DONE\",\"created_at\":\"{checkpoint_at}\",\"content\":\"internal checkpoint excluded from visible history\"}}\n",
        ),
        base = base,
        index = index,
        tool_calls = tool_calls,
        checkpoint_at = checkpoint_at,
    );
    std::fs::create_dir_all(path.parent().expect("transcript parent")).expect("transcript dirs");
    std::fs::write(path, body).expect("write Antigravity transcript fixture");
}

pub fn antigravity_host_projection_fixture(
    root: &std::path::Path,
) -> AntigravityHostProjectionFixture {
    let base_timestamp = "2026-07-13T23:23:09Z"
        .parse::<jiff::Timestamp>()
        .expect("fixed fixture timestamp");
    let antigravity_home = crate::utils::path::normalize_path_lexical(&root.join("antigravity"));
    std::fs::create_dir_all(antigravity_home.join("brain")).expect("brain dir");
    std::fs::create_dir_all(antigravity_home.join("cache")).expect("cache dir");

    for index in ANTIGRAVITY_BENCH_LIVE_ROWS..ANTIGRAVITY_BENCH_CONVERSATIONS {
        let id = antigravity_bench_conversation_id(index);
        let path = antigravity_bench_transcript_path(&antigravity_home, &id);
        write_antigravity_bench_transcript(&path, index, base_timestamp, false);
    }
    for index in 0..ANTIGRAVITY_BENCH_LIVE_ROWS {
        let id = antigravity_bench_conversation_id(index);
        let path = antigravity_bench_transcript_path(&antigravity_home, &id);
        let running = index == 0 || index >= ANTIGRAVITY_BENCH_ROOT_PANES;
        write_antigravity_bench_transcript(&path, index, base_timestamp, running);
    }

    let workspaces: Vec<std::path::PathBuf> = (0..ANTIGRAVITY_BENCH_WORKSPACES)
        .map(|index| {
            let dir = crate::utils::path::normalize_path_lexical(
                &root.join(format!("workspaces/ws-{index:02}")),
            );
            std::fs::create_dir_all(&dir).expect("workspace dir");
            dir
        })
        .collect();

    let mut index_map = std::collections::BTreeMap::new();
    for (index, workspace) in workspaces.iter().enumerate() {
        let current = if index < ANTIGRAVITY_BENCH_WORKSPACES - 2 {
            antigravity_bench_conversation_id(index)
        } else {
            antigravity_bench_conversation_id(
                ANTIGRAVITY_BENCH_LIVE_ROWS + (index - (ANTIGRAVITY_BENCH_WORKSPACES - 2)),
            )
        };
        index_map.insert(workspace.clone(), current);
    }
    for extra in 0..ANTIGRAVITY_BENCH_INDEX_ARCHIVED_KEYS {
        let archived = crate::utils::path::normalize_path_lexical(
            &root.join(format!("workspaces/archived-{extra:03}")),
        );
        index_map.insert(
            archived,
            antigravity_bench_conversation_id(ANTIGRAVITY_BENCH_LIVE_ROWS + 2 + extra),
        );
    }
    std::fs::write(
        antigravity_home.join("cache/last_conversations.json"),
        serde_json::to_vec(&index_map).expect("serialize last_conversations.json"),
    )
    .expect("write last_conversations.json");

    let bench_login: crate::ids::LoginName = "bench".parse().expect("valid bench login");
    let kind = crate::ids::AgentKind::new_unchecked("antigravity");
    let mut machine = crate::config::MachineConfig::default();
    machine.accounts.antigravity.insert(
        bench_login.clone(),
        crate::config::NamedAccount {
            home: Some(antigravity_home.clone()),
            history: crate::config::AccountHistory::Standalone,
            ..Default::default()
        },
    );
    machine
        .accounts
        .use_accounts
        .insert(kind.clone(), bench_login.clone());

    let panes: Vec<crate::pane::PaneRef> = workspaces
        .iter()
        .enumerate()
        .map(|(index, workspace)| crate::pane::PaneRef {
            pane_id: crate::ids::PaneId::from_parts(
                crate::ids::MuxName::Zellij,
                format!("terminal_{}", index + 1),
            ),
            session_name: fleet::SESSION_NAME.to_owned(),
            view_id: Some(format!("tab_{}", index % 8)),
            view_kind: Some(crate::ids::ViewKind::Tab),
            view_name: Some(format!("Tab #{}", (index % 8) + 1)),
            title: None,
            is_floating: false,
            command: Some("agy".to_owned()),
            foreground_cmdline: Some("agy".to_owned()),
            spawn_command: None,
            cwd: Some(workspace.to_string_lossy().into_owned()),
            pane_pid: None,
            pane_process_start: Some(base_timestamp),
            hosted_agent_kind: Some(kind.clone()),
            hosted_agent_process_start: Some(base_timestamp),
            resumed_session_id: None,
            elevated_agent: None,
            first_seen_at_ms: None,
        })
        .collect();

    let mut agents = Vec::with_capacity(ANTIGRAVITY_BENCH_LIVE_ROWS);
    for index in 0..ANTIGRAVITY_BENCH_LIVE_ROWS {
        let id = antigravity_bench_conversation_id(index);
        let transcript = antigravity_bench_transcript_path(&antigravity_home, &id);
        let workspace_index = if index < ANTIGRAVITY_BENCH_WORKSPACES {
            index
        } else {
            index - ANTIGRAVITY_BENCH_WORKSPACES
        };
        let mut agent = agent_state("antigravity", &id, base_timestamp);
        agent.status = if index == 0 || index >= ANTIGRAVITY_BENCH_ROOT_PANES {
            crate::agents::AgentStatus::Running
        } else {
            crate::agents::AgentStatus::Idle
        };
        agent.registered_at = Some(base_timestamp);
        agent.last_activity = base_timestamp;
        agent.worktree_path = Some(workspaces[workspace_index].to_string_lossy().into_owned());
        agent.transcript_path = Some(transcript.to_string_lossy().into_owned());
        agent.login = Some(bench_login.clone());
        agent.launch_id = Some(crate::ids::AgentSessionId::from(format!(
            "launch-agy-{index:02}"
        )));

        if let Some(pane) = panes.get(index) {
            agent.pane = Some(pane.clone());
            if index >= ANTIGRAVITY_BENCH_ROOT_PANES {
                agent.parent_agent_id = Some(crate::ids::AgentSessionId::from(
                    antigravity_bench_conversation_id(0),
                ));
                agent.launch_depth = Some(1);
            }
        } else if index < ANTIGRAVITY_BENCH_LIVE_ROWS - 1 {
            agent.parent_agent_id = Some(crate::ids::AgentSessionId::from(
                antigravity_bench_conversation_id(workspace_index),
            ));
            agent.launch_depth = Some(1);
        }
        agents.push(agent);
    }

    let workspace_id = crate::ids::WorkspaceId::from_project_root(&workspaces[0]);
    let state = crate::disk::paths::StatePaths::under(workspace_id.clone(), &root.join("state"))
        .expect("fixture state paths");
    state.ensure_dirs().expect("fixture state dirs");
    let runtime =
        crate::disk::paths::RuntimePaths::under(workspace_id.clone(), &root.join("runtime"))
            .expect("fixture runtime paths");
    runtime.ensure_dirs().expect("fixture runtime dirs");

    let snapshot = crate::store::snapshot::SidebarSnapshot::build_with_agents(
        workspace_id,
        agents,
        base_timestamp,
    );
    let active_transcript =
        antigravity_bench_transcript_path(&antigravity_home, &antigravity_bench_conversation_id(0));

    AntigravityHostProjectionFixture {
        state,
        runtime,
        snapshot,
        panes,
        machine,
        last_published: std::cell::RefCell::new(None),
        active_transcript,
        active_step: std::cell::Cell::new(0),
        base_timestamp,
    }
}

pub mod fleet {
    use crate::agents::account::{AccountsCache, ProviderRecord};
    use crate::agents::lifecycle::LifecycleSignal;
    use crate::agents::{AgentLifecycleObservation, LaunchParams};
    use crate::disk::paths::StatePaths;
    use crate::ids::{AgentSessionId, MuxName, PaneId, ViewKind, WorkspaceId};
    use crate::pane::PaneRef;
    use crate::sidebar::produce::ProduceOptions;
    use crate::store::event::EventEnvelope;
    use crate::store::event_log;
    use crate::{RuntimePaths, agents, sidebar};

    use std::io;

    pub const SESSION_NAME: &str = "rimz-perf";

    /// One registered agent lifecycle event for a synthetic fleet slot.
    pub fn registered_lifecycle(workspace_id: &WorkspaceId, slot: usize) -> EventEnvelope {
        EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            format!("sess-{slot}"),
            "claude",
            "SessionStart",
            &registered_observation(slot),
        )
    }

    /// Live session panes shaped like `list-panes` output, with no cwd so the
    /// fleet stays off per-worktree git enrichment unless a test adds roots.
    pub fn synthetic_panes(n: usize) -> Vec<PaneRef> {
        (0..n).map(synthetic_pane).collect()
    }

    /// Append `history_events` lifecycle frames spread across `fleet` slots.
    pub fn seed_fleet_store(
        paths: &StatePaths,
        fleet: usize,
        history_events: usize,
    ) -> event_log::Result<()> {
        if fleet == 0 {
            return Ok(());
        }
        for i in 0..history_events {
            event_log::append(
                &paths.events_log,
                &registered_lifecycle(&paths.workspace_id, i % fleet),
            )?;
        }
        Ok(())
    }

    /// Stage `agents` retained history sessions into `agents.carryover.json`
    /// through a real rotation, each row carrying a `prompt_bytes` prompt so a
    /// row weighs what a production carryover row does (kilobytes, not bytes).
    /// History ids (`history-{i}`) never collide with the live fleet's slots.
    pub fn seed_history_carryover(
        store: &crate::Store,
        agents: usize,
        prompt_bytes: usize,
    ) -> crate::store::Result<()> {
        let paths = store.paths();
        let prompt = "p".repeat(prompt_bytes);
        for i in 0..agents {
            let mut observation = registered_observation(i);
            observation.agent_id = Some(AgentSessionId::from(format!("history-{i}")));
            observation.prompt = crate::agents::SanitizedPrompt::new(Some(&prompt));
            observation.transcript_path = Some(format!("/history/transcripts/history-{i}.jsonl"));
            event_log::append(
                &paths.events_log,
                &EventEnvelope::agent_lifecycle(
                    paths.workspace_id.clone(),
                    format!("history-{i}"),
                    "claude",
                    "UserPromptSubmit",
                    &observation,
                ),
            )?;
        }
        store.rotate_event_log(1, None)?;
        Ok(())
    }

    /// Representative retained history: 98% ended, 39% with pane argv, unique
    /// names and ids, and compact row sizes of about 4.8/13.2/35.9 kB (p50/p90/max).
    pub fn seed_ended_carryover(store: &crate::Store, rows: usize) -> crate::store::Result<()> {
        seed_carryover(store, rows, false, EndedText::Full)
    }

    /// The same history as [`seed_ended_carryover`] in the shape a rotation
    /// writes today: every row keeps prompt labels and ended rows drop pane argv.
    pub fn seed_trimmed_carryover(store: &crate::Store, rows: usize) -> crate::store::Result<()> {
        seed_carryover(store, rows, false, EndedText::Trimmed)
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum EndedText {
        Full,
        Trimmed,
    }

    fn seed_carryover(
        store: &crate::Store,
        rows: usize,
        all_ended: bool,
        ended_text: EndedText,
    ) -> crate::store::Result<()> {
        let at = jiff::Timestamp::now();
        let mut names = std::collections::BTreeMap::new();
        let agents: Vec<_> = (0..rows)
            .map(|index| {
                let mut agent = super::agent_state("claude", &format!("history-{index}"), at);
                let name = format!("historical-{index}");
                names.insert(name.clone(), (agent.kind.clone(), agent.agent_id.clone()));
                agent.name = Some(name);
                agent.kind_ordinal = Some(u32::try_from(index + 1).expect("fixture ordinal"));
                agent.ended_at = (all_ended || (index % 100 * 37) % 100 < 98).then_some(at);
                agent.task = Some("history task".to_owned());
                agent.first_prompt = Some(String::new());
                agent.prompt = Some(String::new());
                if index % 100 < 39 {
                    let mut pane = synthetic_pane(index);
                    pane.foreground_cmdline = Some(String::new());
                    pane.spawn_command = Some(String::new());
                    agent.pane = Some(pane);
                }
                let target_bytes: usize = match index % 100 {
                    0..51 => 4_800,
                    51..91 => 13_200,
                    91..99 => 20_000,
                    _ => 35_900,
                };
                let base_bytes = serde_json::to_vec(&agent).expect("fixture row").len();
                let fields = if agent.pane.is_some() { 4 } else { 2 };
                let prompt = "p".repeat(target_bytes.saturating_sub(base_bytes) / fields);
                agent.first_prompt = Some(prompt.clone());
                agent.prompt = Some(prompt.clone());
                if let Some(pane) = &mut agent.pane {
                    pane.foreground_cmdline = Some(prompt.clone());
                    pane.spawn_command = Some(prompt);
                }
                if ended_text == EndedText::Trimmed {
                    agent.normalize_prompt_labels();
                    agent.trim_ended_text();
                }
                agent
            })
            .collect();
        crate::disk::atomic::write_temp_then_rename(
            &store.paths().agents_carryover,
            &serde_json::json!({
                "agents": agents,
                "agent_identity": {"names": names, "next_ordinal": {"claude": rows + 1}},
                "resume_outcomes": [],
            }),
        )
        .map_err(crate::store::snapshot::SnapshotErr::from)?;
        Ok(())
    }

    /// Independent live-agent, live-pane, and ended-history dimensions.
    #[derive(Clone, Copy, Debug)]
    pub struct ScaleRoom {
        pub agents: usize,
        pub panes: usize,
        pub ended_sessions: usize,
        pub orphan_contexts: usize,
    }

    /// Seed a room with fresh producer inputs and return its live pane frame.
    pub fn seed_scale_room(
        paths: &StatePaths,
        runtime: &RuntimePaths,
        room: ScaleRoom,
    ) -> io::Result<sidebar::frame::PaneFrame> {
        let store = crate::Store::open(paths.clone(), runtime.clone()).map_err(io::Error::other)?;
        seed_carryover(&store, room.ended_sessions, true, EndedText::Full)
            .map_err(io::Error::other)?;
        let mut panes = synthetic_panes(room.panes);
        for slot in 0..room.agents {
            event_log::append(
                &paths.events_log,
                &registered_lifecycle(&paths.workspace_id, slot),
            )
            .map_err(io::Error::other)?;
        }
        for slot in 0..room.agents {
            seed_live_launch_text(
                &store,
                std::path::Path::new("/usr/bin/rimz"),
                AgentSessionId::from(format!("agent-{slot}")),
                panes.get_mut(slot),
            )?;
        }
        for slot in 0..room.orphan_contexts {
            crate::store::agent_context::write(
                runtime,
                "claude",
                &format!("orphan-{slot}"),
                &serde_json::from_value(serde_json::json!({
                    "source": "claude",
                    "model_id": "claude-opus-4-8",
                    "observed_at": "2026-01-01T00:00:00Z",
                }))
                .map_err(io::Error::other)?,
                None,
                false,
            )
            .map_err(io::Error::other)?;
        }
        publish_fresh_produce_inputs_for_panes(runtime, panes.clone())?;
        Ok(sidebar::frame::assemble_frame(
            panes,
            crate::utils::time::unix_now_ms(),
            SESSION_NAME,
        ))
    }

    /// Observe a production-encoded team launch and a 2,400-byte prompt.
    /// Cancel the setup turn so the fixture starts idle, retaining its text.
    pub fn seed_live_launch_text(
        store: &crate::Store,
        rimz_bin: &std::path::Path,
        agent_id: AgentSessionId,
        mut pane: Option<&mut PaneRef>,
    ) -> io::Result<()> {
        use crate::config::PromptSource;
        use crate::harness::launch::{ExecAction, ExecRequest, exec_argv};
        use crate::harness::team_prompt::{Consensus, TeamPrompt};

        let mut prompt =
            "Inspect the repository, implement the assigned task, and verify it.\n".repeat(40);
        prompt.truncate(2_400);
        let mut request =
            ExecRequest::bare_launch(crate::ids::AgentKind::new_unchecked("claude"), Vec::new());
        request.action = ExecAction::Launch {
            prompt: Some(prompt.clone()),
            extra_args: Vec::new(),
        };
        request.worktree_path = pane
            .as_ref()
            .and_then(|pane| pane.cwd.as_ref().map(std::path::PathBuf::from));
        request.identity.name = Some(agent_id.to_string());
        request.identity.launch_id = Some(format!("launch_{agent_id}"));
        request.identity.params = LaunchParams {
            team: Some("forge".into()),
            role: Some("coder".into()),
            channel: Some("feature".into()),
            profile: Some("implementer".into()),
            model: Some("claude-opus-4-8".into()),
            effort: Some("high".into()),
            ..LaunchParams::default()
        };
        request.system_prompt_file = Some(PromptSource::Text {
            origin: "implementer.md".into(),
            text: "Implement your team's task and prove it against the existing suite.".into(),
        });
        request.team_prompt = Some(TeamPrompt {
            consensus: Consensus::BuiltIn,
            files: vec![PromptSource::Text {
                origin: "forge.md".into(),
                text: "Coordinate with the team and record the evidence in the handoff.".into(),
            }],
        });
        let command = exec_argv(rimz_bin, store.runtime_paths(), &request)
            .map_err(io::Error::other)?
            .join(" ");
        if let Some(pane) = &mut pane {
            // The wrapper in the foreground names its provider to the pane binder.
            pane.command = Some("rimz".to_owned());
            pane.spawn_command = Some(command.clone());
            pane.foreground_cmdline = Some(command);
        }
        for (event, signal, prompt) in [
            (
                "UserPromptSubmit",
                LifecycleSignal::TurnStarted { turn_id: None },
                crate::agents::SanitizedPrompt::new(Some(&prompt)),
            ),
            (
                "TurnInterrupted",
                LifecycleSignal::TurnInterrupted { turn_id: None },
                None,
            ),
        ] {
            let mut observation = AgentLifecycleObservation::new(Some(agent_id.clone()), signal);
            observation.prompt = prompt;
            observation.pane_stamp = pane.as_deref().cloned();
            event_log::append(
                &store.paths().events_log,
                &EventEnvelope::agent_lifecycle(
                    store.paths().workspace_id.clone(),
                    SESSION_NAME,
                    "claude",
                    event,
                    &observation,
                ),
            )
            .map_err(io::Error::other)?;
        }
        Ok(())
    }

    /// Publish complete snapshot caches after raw fixture appends, bypassing the cadence gate.
    pub fn checkpoint_fleet_store(store: &crate::Store) -> io::Result<()> {
        let stamp = store
            .paths()
            .checkpoint_publish_stamp()
            .ok_or_else(|| io::Error::other("fixture has no runtime checkpoint"))?;
        std::fs::remove_file(stamp)?;
        store
            .append_event(&EventEnvelope::new(
                store.paths().workspace_id.clone(),
                "fixture",
                "rimz",
                "bench",
                "bench.fixture_ready",
                serde_json::json!({}),
            ))
            .map_err(io::Error::other)
    }

    /// Append lifecycle frames bound to synthetic panes with real worktree paths.
    pub fn seed_fleet_store_with_panes(
        paths: &StatePaths,
        panes: &[PaneRef],
        history_events: usize,
    ) -> event_log::Result<()> {
        if panes.is_empty() {
            return Ok(());
        }
        for i in 0..history_events {
            let slot = i % panes.len();
            event_log::append(
                &paths.events_log,
                &registered_lifecycle_for_pane(&paths.workspace_id, slot, &panes[slot]),
            )?;
        }
        Ok(())
    }

    /// Publish fresh pane, spending, and account sidecars for warm produce. A producer that
    /// already produced sees the new pane frame only after
    /// [`sidebar::produce::SnapshotProducer::adopt_published_frame`].
    pub fn publish_fresh_produce_inputs(runtime: &RuntimePaths, fleet: usize) -> io::Result<()> {
        publish_fresh_produce_inputs_for_panes(runtime, synthetic_panes(fleet))
    }

    /// Publish fresh pane, spending, and account sidecars for custom pane shapes. A producer
    /// that already produced sees the new pane frame only after
    /// [`sidebar::produce::SnapshotProducer::adopt_published_frame`].
    pub fn publish_fresh_produce_inputs_for_panes(
        runtime: &RuntimePaths,
        panes: Vec<PaneRef>,
    ) -> io::Result<()> {
        let now_ms = crate::utils::time::unix_now_ms();
        let frame = sidebar::frame::assemble_frame(panes, now_ms, SESSION_NAME);
        sidebar::produce::publish_test_pane_frame(runtime, &frame).map_err(io::Error::other)?;

        if !agents::spending::write_provider_spending_cache(
            &runtime.shared_provider_spending_path(),
            &agents::spending::ProviderSpendingCache {
                refreshed_at_ms: now_ms,
                day_cutoff_secs: agents::spending::local_day_start_secs(now_ms / 1000, None)
                    .expect("current timestamp has a local day start"),
                timezone: "UTC".into(),
                chart: agents::spending::ChartSpend {
                    today: (now_ms / 86_400_000) as i64,
                    ..Default::default()
                },
                spending: agents::spending::Spending::default(),
                ..Default::default()
            },
        ) {
            return Err(io::Error::other("provider spending cache write failed"));
        }

        let accounts = AccountsCache {
            logins: agents::known_kinds()
                .map(|kind| {
                    (
                        crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(
                            kind,
                        )),
                        ProviderRecord {
                            consecutive_failures: 0,
                            version_probed_at_ms: None,
                            inputs_stamp: None,
                            profile: None,
                            probe_error: None,
                            login: None,
                            probed_at_ms: now_ms,
                            ok: false,
                            account: None,
                            login_at_ms: None,
                            stamps: Default::default(),
                            live_credentials: Default::default(),
                        },
                    )
                })
                .collect(),
        };
        let accounts = serde_json::to_vec(&accounts).map_err(io::Error::other)?;
        std::fs::write(runtime.shared_accounts_path(), accounts)?;
        Ok(())
    }

    /// Zellij-shaped produce options for the synthetic fleet.
    pub fn produce_options() -> ProduceOptions {
        ProduceOptions {
            mux: MuxName::Zellij,
            session_name: SESSION_NAME.to_owned(),
            exclude: None,
            min_pane_cache_ms: None,
            min_roots_cache_ms: None,
            min_topology_produced_at_ms: None,
            hibernated_panes: Default::default(),
            agent_panes: Default::default(),
            diag: crate::diag::DiagSink::disabled(),
        }
    }

    fn registered_lifecycle_for_pane(
        workspace_id: &WorkspaceId,
        slot: usize,
        pane: &PaneRef,
    ) -> EventEnvelope {
        let mut observation = registered_observation(slot);
        observation.worktree_path = pane.cwd.clone();
        observation.pane_id = Some(pane.pane_id.clone());
        EventEnvelope::agent_lifecycle(
            workspace_id.clone(),
            format!("sess-{slot}"),
            "claude",
            "SessionStart",
            &observation,
        )
    }

    fn registered_observation(slot: usize) -> AgentLifecycleObservation {
        AgentLifecycleObservation {
            on_screen: None,
            state_snapshot: None,
            ask_queue: None,
            agent_id: Some(AgentSessionId::from(format!("agent-{slot}"))),
            agent_name: None,
            launch_id: None,
            launch: LaunchParams::default(),
            signal: LifecycleSignal::Registered,
            agent_pid: None,
            account_key: None,
            agent_process_start: None,
            runtime_owner: None,
            worktree_path: None,
            worktree_branch: Some(format!("wt-{slot}")),
            task: None,
            prompt: None,
            description: None,
            transcript_path: None,
            origin: None,
            compacted_from: None,
            retired_context_tokens: None,
            usage: crate::agents::AgentUsageSummary::default(),
            pane_id: None,
            pane_stamp: None,
            parent_agent_id: None,
            background_shells: None,
            background_scripts: None,
            script_ask: false,
        }
    }

    fn synthetic_pane(i: usize) -> PaneRef {
        PaneRef {
            pane_id: PaneId::from_parts(MuxName::Zellij, format!("terminal_{i}")),
            session_name: SESSION_NAME.to_owned(),
            view_id: Some(format!("tab_{}", i % 8)),
            view_kind: Some(ViewKind::Tab),
            view_name: None,
            title: None,
            is_floating: false,
            command: Some("zsh".to_owned()),
            foreground_cmdline: None,
            spawn_command: None,
            cwd: None,
            pane_pid: None,
            pane_process_start: None,
            hosted_agent_kind: None,
            hosted_agent_process_start: None,
            resumed_session_id: None,
            elevated_agent: None,
            first_seen_at_ms: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_host_projection_fixture_drives_host_pass_and_pane_demands() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = antigravity_host_projection_fixture(temp.path());

        let first = fixture.run_pass();
        assert!(first.published, "first pass writes initial publication");
        assert!(
            first.observations >= ANTIGRAVITY_BENCH_LIVE_ROWS,
            "first pass should discover at least the 17 live rows, got {}",
            first.observations
        );

        let unchanged = fixture.run_pass();
        assert!(
            !unchanged.published,
            "unchanged pass hits equality skip without rewriting"
        );
        assert_eq!(unchanged.observations, first.observations);

        fixture.advance_active_transcript();
        let changed = fixture.run_pass();
        assert!(
            changed.published,
            "advancing the active conversation transcript must trigger a rewrite"
        );
        assert_eq!(changed.observations, first.observations);

        let settled = fixture.run_pass();
        assert!(
            !settled.published,
            "second pass after advance skips again once last_published catches up"
        );

        // Verify the fixture's snapshot and admitted panes produce exact PerPane demands for
        // Task 2: all 14 workspaces settled on their stamped root or launched-child session, plus
        // 17 live recorded rows (3 paneless) in those workspaces.
        let admitted = fixture
            .snapshot
            .card_admitted_live_panes(fixture.panes.clone(), None);
        assert_eq!(admitted.len(), ANTIGRAVITY_BENCH_WORKSPACES);

        let kind = crate::ids::AgentKind::new_unchecked("antigravity");
        let workspaces: Vec<std::path::PathBuf> = (0..ANTIGRAVITY_BENCH_WORKSPACES)
            .map(|index| {
                crate::utils::path::normalize_path_lexical(
                    &temp.path().join(format!("workspaces/ws-{index:02}")),
                )
            })
            .collect();
        let demands = fixture
            .snapshot
            .pane_session_demands(&admitted, &kind, &workspaces);
        assert_eq!(demands.len(), ANTIGRAVITY_BENCH_WORKSPACES);
        for (index, demand) in demands.iter().enumerate() {
            assert_eq!(demand.workspace, workspaces[index]);
            assert_eq!(demand.panes.len(), 1);
            let expected_id =
                crate::ids::AgentSessionId::from(antigravity_bench_conversation_id(index));
            assert_eq!(demand.panes[0].own.len(), 1);
            assert_eq!(demand.panes[0].own[0].id, expected_id);
            assert!(
                demand.panes[0].own[0]
                    .transcript_path
                    .as_deref()
                    .is_some_and(std::path::Path::is_file),
                "pane {index} transcript_path hint should point at its transcript file"
            );
            assert_eq!(
                demand.fresh_window(|id| id == &expected_id),
                None,
                "pane {index} should be settled once its own session is found"
            );
        }

        let live_rows: Vec<_> = fixture
            .snapshot
            .agents
            .iter()
            .filter(|agent| {
                agent.kind == kind && agent.ended_at.is_none() && !agent.agent_id.is_provisional()
            })
            .collect();
        assert_eq!(live_rows.len(), ANTIGRAVITY_BENCH_LIVE_ROWS);
        assert_eq!(
            live_rows
                .iter()
                .filter(|agent| agent.pane.is_none())
                .count(),
            3
        );
        assert_eq!(
            live_rows
                .iter()
                .filter(|agent| agent.is_launched_child())
                .count(),
            6
        );
    }
}
