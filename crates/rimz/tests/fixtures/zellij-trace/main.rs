//! Stateful `zellij`-shaped trace shim used across the integration suites.
//!
//! Writes one `argv0\targv1\t...\n` line per invocation to `$RIMZ_TEST_ZELLIJ_LOG`, then returns a
//! small zellij-shaped response or applies stateful filesystem side effects.
//! Tests set `$RIMZ_TEST_ZELLIJ_MODE` for injected write and session-birth failures.
//! `$RIMZ_TEST_ZELLIJ_HOLD_ESCAPE` holds lone Escape writes until the log path with extension
//! `.escape-released` exists (10 s timeout).
//! `$RIMZ_TEST_ZELLIJ_FAIL_CLOSE_PANE` makes `action close-pane` exit non-zero after logging it,
//! and `$RIMZ_TEST_ZELLIJ_FAIL_NEW_PANE` does the same for `action new-pane`.
//! With `$RIMZ_TEST_ZELLIJ_LIST_PANES_FILE`, `action close-pane` and `action close-tab` drop the
//! closed pane, or every pane of the closed tab, from that listing.
//! `$RIMZ_TEST_ZELLIJ_FAIL_CLOSE_TAB` makes `action close-tab` exit non-zero after logging it, and
//! `$RIMZ_TEST_ZELLIJ_RUNS_AT_CLOSE_TAB`, a workspace id, logs each of its runs' status first.
//! `$RIMZ_TEST_ZELLIJ_RUNS_AT_LIST_PANES`, `$RIMZ_TEST_ZELLIJ_LIST_PANES_FAIL_AFTER`, and
//! `$RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT` log run statuses, fail after N reads, or swap the panes
//! file at scripted `action list-panes` calls.
//! `$RIMZ_TEST_ZELLIJ_VERSION` overrides the default 0.44.3 version.
//! `$RIMZ_TEST_ZELLIJ_TRACE_CONTEXT` prefixes each trace with its pane context; `list-tabs`
//! reflects recorded tab launches.

use std::env;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

enum Invocation<'a> {
    Version,
    ListSessions,
    ActionQuery(ActionQuery),
    PresenceBoot {
        session: Option<&'a str>,
        configuration: Option<&'a str>,
    },
    DumpTopology {
        session: Option<&'a str>,
        configuration: Option<&'a str>,
    },
    Write,
    Birth,
    Attach,
    Unhandled,
}

enum ActionQuery {
    Clients,
    Panes,
    Tabs,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FailureMode {
    Normal,
    FailWrite,
    FailEnter,
    SocketOverflowOnBirth,
    BirthFails,
}

fn main() {
    let log_path = env::var_os("RIMZ_TEST_ZELLIJ_LOG").expect("RIMZ_TEST_ZELLIJ_LOG unset");
    let log_path = std::path::PathBuf::from(log_path);
    let args = env::args().collect::<Vec<_>>();
    let mut line = args.join("\t");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .expect("open trace log");
    if env::var_os("RIMZ_TEST_ZELLIJ_TRACE_CONTEXT").is_some() {
        line = format!(
            "pane={}\t{line}",
            env::var("ZELLIJ_PANE_ID").unwrap_or_default()
        );
    }
    append_entry(&mut file, &line);
    // RimZ deletes a `--layout` file once the call returns, so keep its panes.
    if env::var_os("RIMZ_TEST_ZELLIJ_LOG_LAYOUTS").is_some()
        && let Some(layout) = args.windows(2).find(|pair| pair[0] == "--layout")
    {
        let contents = std::fs::read_to_string(&layout[1]).expect("read traced layout");
        append_entry(
            &mut file,
            &format!("layout\t{}", contents.replace('\n', " ")),
        );
        append_entry(
            &mut file,
            &format!("layout-json\t{}", serde_json::to_string(&contents).unwrap()),
        );
    }

    let cli = &args[1..];
    if has_pair(cli, "action", "new-tab") {
        if let Ok(id) = env::var("RIMZ_TEST_ZELLIJ_COMPLETE_RUN_AT_OPEN") {
            let paths = rimz::StatePaths::for_workspace(id.parse().unwrap()).unwrap();
            let runtime = rimz::RuntimePaths::for_state(&paths).unwrap();
            let mut runs = rimz::harness::run::list(&paths).unwrap();
            assert_eq!(runs.len(), 1, "run must be published before pane open");
            let record = &mut runs[0];
            assert_eq!(record.status, rimz::store::run::RunStatus::Pending);
            assert!(rimz::store::run::run_waiter_is_live(&runtime, &record.run_id).unwrap());
            record.status = rimz::store::run::RunStatus::Completed;
            record.last_message = Some("completed at pane open".into());
            record.completed_at = Some(jiff::Timestamp::now());
            rimz::harness::run::create(&paths, record).unwrap();
            rimz::store::run::wake_run(&runtime, record);
            append_entry(&mut file, "completed-at-open");
        }
        if env::var_os("RIMZ_TEST_ZELLIJ_TRACE_TIME").is_some() {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            append_entry(&mut file, &format!("new-tab-at\t{}", now.as_nanos()));
        }
        if let Some(path) = env::var_os("RIMZ_TEST_ZELLIJ_ASSIST_LOG") {
            let count = std::fs::read_to_string(path)
                .unwrap_or_default()
                .lines()
                .count();
            append_entry(&mut file, &format!("assists-before-new-tab\t{count}"));
        }
        if env::var_os("RIMZ_TEST_ZELLIJ_FAIL_NEW_TAB").is_some() {
            std::process::exit(1);
        }
        let trace = std::fs::read_to_string(&log_path).expect("read tab launches");
        let tab_id = trace
            .lines()
            .filter(|line| {
                let args = line.split('\t').map(str::to_owned).collect::<Vec<_>>();
                has_pair(&args, "action", "new-tab")
            })
            .count();
        write_stdout(&tab_id.to_string());
    }
    if has_pair(cli, "action", "close-pane")
        && env::var_os("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_PANE").is_some()
    {
        write_stderr("simulated zellij close-pane failure");
        std::process::exit(1);
    }
    if has_pair(cli, "action", "new-pane")
        && env::var_os("RIMZ_TEST_ZELLIJ_FAIL_NEW_PANE").is_some()
    {
        write_stderr("simulated zellij new-pane failure");
        std::process::exit(1);
    }
    if has_pair(cli, "action", "close-pane")
        && let Some(path) = env::var_os("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE")
    {
        let id = cli.windows(2).find(|pair| pair[0] == "--pane-id").unwrap()[1]
            .trim_start_matches("terminal_")
            .parse::<u64>()
            .expect("closed pane id");
        let mut panes: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).expect("read panes")).expect("pane rows");
        panes.retain(|pane| pane["id"].as_u64() != Some(id));
        std::fs::write(path, serde_json::to_vec(&panes).unwrap()).expect("close traced pane");
    }
    if has_pair(cli, "action", "close-tab") {
        if env::var_os("RIMZ_TEST_ZELLIJ_TRACE_TIME").is_some() {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            append_entry(&mut file, &format!("tab-closed-at\t{}", now.as_nanos()));
        }
        if let Ok(id) = env::var("RIMZ_TEST_ZELLIJ_RUNS_AT_CLOSE_TAB") {
            let paths = rimz::StatePaths::for_workspace(id.parse().unwrap()).unwrap();
            for run in rimz::harness::run::list(&paths).unwrap() {
                append_entry(
                    &mut file,
                    &format!("run-before-tab-close\t{:?}", run.status),
                );
            }
        }
        if env::var_os("RIMZ_TEST_ZELLIJ_FAIL_CLOSE_TAB").is_some() {
            write_stderr("simulated zellij close-tab failure");
            std::process::exit(1);
        }
    }
    if has_pair(cli, "action", "close-tab")
        && let Some(path) = env::var_os("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE")
    {
        let tab = cli.windows(2).find(|pair| pair[0] == "--tab-id").unwrap()[1]
            .parse::<u64>()
            .expect("closed tab id");
        let mut panes: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(&path).expect("read panes")).expect("pane rows");
        panes.retain(|pane| pane["tab_id"].as_u64() != Some(tab));
        std::fs::write(path, serde_json::to_vec(&panes).unwrap()).expect("close traced tab");
    }
    if has_pair(cli, "action", "close-pane")
        && let Some(path) = env::var_os("RIMZ_TEST_PANE_LIST").filter(|path| !path.is_empty())
    {
        // The suite's `RIMZ_TEST_PANE_LIST` fixture stands in for the multiplexer, so a
        // closed pane leaves it too.
        let raw = &cli.windows(2).find(|pair| pair[0] == "--pane-id").unwrap()[1];
        let closed = format!("zellij:{raw}");
        if let Ok(bytes) = std::fs::read(&path) {
            let mut panes: Vec<serde_json::Value> =
                serde_json::from_slice(&bytes).expect("pane fixture rows");
            panes.retain(|pane| pane["pane_id"].as_str() != Some(closed.as_str()));
            let tmp = Path::new(&path).with_extension("close.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(&panes).unwrap())
                .expect("write pane fixture");
            std::fs::rename(&tmp, &path).expect("close fixture pane");
        }
    }
    match classify_invocation(cli) {
        Invocation::Version => write_stdout(&format!(
            "zellij {}",
            env::var("RIMZ_TEST_ZELLIJ_VERSION").unwrap_or_else(|_| "0.44.3".to_owned())
        )),
        Invocation::ListSessions => handle_list_sessions(&log_path),
        Invocation::ActionQuery(query) => {
            handle_action_query(query, &log_path, &mut file, arg_after(cli, "--session"))
        }
        Invocation::PresenceBoot {
            session,
            configuration,
        } => handle_presence_boot(&log_path, session, configuration),
        Invocation::DumpTopology {
            session,
            configuration,
        } => handle_dump_topology(&log_path, session, configuration),
        Invocation::Write => handle_write(&log_path, cli),
        Invocation::Birth => handle_birth(&log_path),
        Invocation::Attach => handle_attach(),
        Invocation::Unhandled => {}
    }
}

fn classify_invocation(cli: &[String]) -> Invocation<'_> {
    if let Some(invocation) = classify_leading_invocation(cli) {
        return invocation;
    }
    classify_nested_invocation(cli).unwrap_or(Invocation::Unhandled)
}

fn classify_leading_invocation(cli: &[String]) -> Option<Invocation<'_>> {
    if cli.first().is_some_and(|arg| arg == "--version") {
        return Some(Invocation::Version);
    }
    if cli.first().is_some_and(|arg| arg == "list-sessions") {
        return Some(Invocation::ListSessions);
    }
    if cli.first().is_some_and(|arg| arg == "attach")
        && !cli.get(1).is_some_and(|arg| arg == "--create-background")
    {
        return Some(Invocation::Attach);
    }
    None
}

fn classify_nested_invocation(cli: &[String]) -> Option<Invocation<'_>> {
    if has_pair(cli, "action", "list-tabs") {
        return Some(Invocation::ActionQuery(ActionQuery::Tabs));
    }
    if has_pair(cli, "action", "list-clients") {
        return Some(Invocation::ActionQuery(ActionQuery::Clients));
    }
    if has_pair(cli, "action", "list-panes") {
        return Some(Invocation::ActionQuery(ActionQuery::Panes));
    }
    if has_pair(cli, "--name", "rimz_presence_boot") {
        return Some(Invocation::PresenceBoot {
            session: arg_after(cli, "--session"),
            configuration: arg_after(cli, "--plugin-configuration"),
        });
    }
    if has_pair(cli, "--name", "rimz:dump_topology") {
        return Some(Invocation::DumpTopology {
            session: arg_after(cli, "--session"),
            configuration: arg_after(cli, "--plugin-configuration"),
        });
    }
    if has_prefixed_pair(cli, "action", "write") {
        return Some(Invocation::Write);
    }
    if has_pair_at_start(cli, "attach", "--create-background") {
        return Some(Invocation::Birth);
    }
    None
}

/// Appends one trace entry, newline included, in a single `write`: `writeln!` writes the entry and
/// its newline separately, so two concurrent invocations could interleave as `AB\n\n`.
fn append_entry(file: &mut std::fs::File, entry: &str) {
    file.write_all(format!("{entry}\n").as_bytes())
        .expect("append trace entry");
}

fn handle_list_sessions(log_path: &Path) {
    let scripted = env::var("RIMZ_TEST_ZELLIJ_LIST_SESSIONS").ok();
    if let Some(state) = watchdog_state_path()
        && state.with_extension("attached").exists()
    {
        let observed = state.with_extension("observed-live");
        if observed.exists() {
            write_stderr("No active zellij sessions found.");
            std::process::exit(1);
        }
        std::fs::write(observed, b"").expect("mark live watchdog observation");
        write_stdout_raw(scripted.as_deref().unwrap_or(""));
        return;
    }
    let suppress_created = env::var_os("RIMZ_TEST_ZELLIJ_DISABLE_CREATED_SESSIONS").is_some()
        || trace_mode(log_path).birth_fails();
    let created = if suppress_created {
        Vec::new()
    } else {
        created_sessions(log_path)
    };
    if scripted.is_some() || !created.is_empty() {
        let output = merge_list_sessions(scripted.as_deref().unwrap_or(""), &created);
        write_stdout_raw(&output);
        return;
    }
    write_stderr("No active zellij sessions found.");
    std::process::exit(1);
}

fn handle_action_query(
    query: ActionQuery,
    log_path: &Path,
    log_file: &mut std::fs::File,
    session: Option<&str>,
) {
    match query {
        ActionQuery::Clients => write_stdout_raw(
            &env::var("RIMZ_TEST_ZELLIJ_LIST_CLIENTS")
                .unwrap_or_else(|_| "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n".to_owned()),
        ),
        ActionQuery::Panes => {
            if env::var_os("RIMZ_TEST_ZELLIJ_TRACE_TIME").is_some() {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
                append_entry(log_file, &format!("panes-listed-at\t{}", now.as_nanos()));
            }
            let call_num = if env::var_os("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT").is_some()
                || env::var_os("RIMZ_TEST_ZELLIJ_LIST_PANES_FAIL_AFTER").is_some()
            {
                let trace = std::fs::read_to_string(log_path).expect("read list-panes trace");
                trace
                    .lines()
                    .filter(|line| {
                        let args = line.split('\t').map(str::to_owned).collect::<Vec<_>>();
                        has_pair(&args, "action", "list-panes")
                    })
                    .count()
            } else {
                0
            };
            if let Some(script_dir) = env::var_os("RIMZ_TEST_ZELLIJ_LIST_PANES_SCRIPT")
                && let Some(panes_file) = env::var_os("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE")
            {
                let scripted = Path::new(&script_dir).join(format!("{call_num}.json"));
                if scripted.exists() {
                    std::fs::copy(&scripted, &panes_file).expect("apply scripted panes");
                }
            }
            if let Ok(id) = env::var("RIMZ_TEST_ZELLIJ_RUNS_AT_LIST_PANES") {
                let paths = rimz::StatePaths::for_workspace(id.parse().unwrap()).unwrap();
                let mut runs = rimz::harness::run::list(&paths)
                    .unwrap()
                    .into_iter()
                    .map(|run| {
                        let label = run
                            .agent_id
                            .map(|agent| agent.as_str().to_owned())
                            .or(run.agent_name)
                            .unwrap_or_else(|| run.run_id.as_str().to_owned());
                        (label, format!("{:?}", run.status))
                    })
                    .collect::<Vec<_>>();
                runs.sort();
                let runs = runs
                    .into_iter()
                    .map(|(label, status)| format!("{label}={status}"))
                    .collect::<Vec<_>>()
                    .join(",");
                let mut pane_ids = env::var_os("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE")
                    .and_then(|path| std::fs::read(path).ok())
                    .and_then(|bytes| serde_json::from_slice::<Vec<serde_json::Value>>(&bytes).ok())
                    .map(|rows| {
                        rows.into_iter()
                            .filter_map(|row| row["id"].as_u64())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                pane_ids.sort();
                let pane_ids = pane_ids
                    .into_iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                append_entry(
                    log_file,
                    &format!("runs-at-pane-list\t{runs}\tpanes={pane_ids}"),
                );
            }
            if let Ok(limit) = env::var("RIMZ_TEST_ZELLIJ_LIST_PANES_FAIL_AFTER")
                && let Ok(limit) = limit.parse::<usize>()
                && call_num > limit
            {
                write_stderr("simulated zellij list-panes failure");
                std::process::exit(1);
            }
            if let Some(path) = env::var_os("RIMZ_TEST_ZELLIJ_LIST_PANES_FILE") {
                write_stdout_raw(&std::fs::read_to_string(path).expect("read panes"));
            } else if let Ok(panes) = env::var("RIMZ_TEST_ZELLIJ_LIST_PANES") {
                write_stdout_raw(&panes);
            } else if session.is_some_and(|session| {
                created_sessions(log_path)
                    .iter()
                    .any(|born| born == session)
            }) {
                // The suite's `common::room::MATERIALIZED_ROOM_PANES`, copied.
                write_stdout_raw(
                    r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"rimz-sidebar"},{"id":2,"is_plugin":false,"tab_id":1,"title":"sh"}]"#,
                );
            }
        }
        ActionQuery::Tabs => {
            let trace = std::fs::read_to_string(log_path).expect("read tab launches");
            let mut tabs = vec![
                serde_json::json!({"name": "main", "tab_id": 0, "selectable_tiled_panes_count": 1}),
            ];
            tabs.extend(trace.lines().filter_map(|line| {
                let args = line.split('\t').map(str::to_owned).collect::<Vec<_>>();
                has_pair(&args, "action", "new-tab")
                    .then(|| arg_after(&args, "--name").map(str::to_owned))
            }).enumerate().map(|(index, name)| {
                serde_json::json!({"name": name, "tab_id": index + 1, "selectable_tiled_panes_count": 1})
            }));
            write_stdout(&serde_json::to_string(&tabs).expect("serialize tabs"));
        }
    }
}

fn handle_attach() {
    let Some(state) = watchdog_state_path() else {
        return;
    };
    std::fs::write(state.with_extension("pid"), std::process::id().to_string())
        .expect("record attached client pid");
    std::fs::write(state.with_extension("attached"), b"").expect("mark attached client");
    if env::var_os("RIMZ_TEST_ZELLIJ_WATCHDOG_ATTACH_EXIT").is_some() {
        let observed_live = state.with_extension("observed-live");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !observed_live.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "watchdog did not observe the attached session before the deadline"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        return;
    }
    std::thread::park_timeout(std::time::Duration::from_secs(60));
}

fn watchdog_state_path() -> Option<std::path::PathBuf> {
    env::var_os("RIMZ_TEST_ZELLIJ_WATCHDOG_STATE").map(std::path::PathBuf::from)
}

fn handle_presence_boot(log_path: &Path, session: Option<&str>, configuration: Option<&str>) {
    if let (Some(session), Some(configuration)) = (session, configuration) {
        let mut configurations = read_presence_configurations(log_path);
        configurations.insert(session.to_owned(), configuration.to_owned());
        std::fs::write(
            presence_configurations_path(log_path),
            serde_json::to_vec(&configurations).expect("serialize presence configurations"),
        )
        .expect("write presence configurations");
    }
}

fn handle_dump_topology(log_path: &Path, session: Option<&str>, configuration: Option<&str>) {
    let recorded =
        session.and_then(|session| read_presence_configurations(log_path).remove(session));
    if let Some(session) = session
        && let Some(configuration) = configuration.or(recorded.as_deref())
        && let Some(workspace_id) = configuration_value(configuration, "workspace_id")
    {
        write_topology_cache(session, workspace_id);
    }
}

fn presence_configurations_path(log_path: &Path) -> std::path::PathBuf {
    log_path.with_extension("presence.json")
}

fn read_presence_configurations(log_path: &Path) -> std::collections::BTreeMap<String, String> {
    std::fs::read(presence_configurations_path(log_path))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn handle_write(log_path: &Path, args: &[String]) {
    match trace_mode(log_path) {
        FailureMode::FailWrite => {
            write_stderr("simulated zellij write failure");
            std::process::exit(7);
        }
        FailureMode::FailEnter
            if has_pair(args, "action", "write") && args.last().is_some_and(|arg| arg == "13") =>
        {
            write_stderr("simulated zellij Enter failure");
            std::process::exit(7);
        }
        FailureMode::Normal
        | FailureMode::FailEnter
        | FailureMode::SocketOverflowOnBirth
        | FailureMode::BirthFails => {}
    }
    if env::var_os("RIMZ_TEST_ZELLIJ_HOLD_ESCAPE").is_none()
        || !matches!(
            args,
            [.., action, write, flag, _, byte]
                if action == "action"
                    && write == "write"
                    && flag == "--pane-id"
                    && byte == "27"
        )
    {
        return;
    }
    let released = log_path.with_extension("escape-released");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !released.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "RIMZ_TEST_ZELLIJ_HOLD_ESCAPE was not released within 10 s"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn handle_birth(log_path: &Path) {
    match trace_mode(log_path) {
        FailureMode::SocketOverflowOnBirth => {
            write_stderr("failed to bind socket: File name too long");
            std::process::exit(5);
        }
        FailureMode::BirthFails => {
            write_stderr("simulated zellij birth failure");
            std::process::exit(5);
        }
        FailureMode::Normal | FailureMode::FailWrite | FailureMode::FailEnter => {}
    }
}

fn has_pair(args: &[String], first: &str, second: &str) -> bool {
    args.windows(2)
        .any(|window| window[0] == first && window[1] == second)
}

fn has_prefixed_pair(args: &[String], first: &str, second_prefix: &str) -> bool {
    args.windows(2)
        .any(|window| window[0] == first && window[1].starts_with(second_prefix))
}

fn has_pair_at_start(args: &[String], first: &str, second: &str) -> bool {
    args.first().is_some_and(|arg| arg == first) && args.get(1).is_some_and(|arg| arg == second)
}

fn created_sessions(log_path: &Path) -> Vec<String> {
    let Ok(log) = std::fs::read_to_string(log_path) else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for line in log.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        for window in fields.windows(3) {
            if window[0] == "attach" && window[1] == "--create-background" {
                let session = window[2];
                if !sessions.iter().any(|seen| seen == session) {
                    sessions.push(session.to_owned());
                }
            }
        }
    }
    sessions
}

fn mode_path(log_path: &Path) -> std::path::PathBuf {
    log_path.with_extension("mode")
}

fn trace_mode(log_path: &Path) -> FailureMode {
    if env::var_os("RIMZ_TEST_ZELLIJ_RECOVER_AFTER_RESET").is_some()
        && std::fs::read_to_string(log_path).is_ok_and(|trace| {
            // Sidebar birth and the health retry delete first; reset deletes third.
            trace
                .lines()
                .filter(|line| line.split('\t').any(|arg| arg == "delete-session"))
                .count()
                >= 3
        })
    {
        return FailureMode::Normal;
    }
    mode_from_log_path(log_path)
        .or_else(|| {
            env::var("RIMZ_TEST_ZELLIJ_MODE")
                .ok()
                .filter(|value| !value.is_empty())
                .map(|value| FailureMode::from(value.as_str()))
        })
        .or_else(|| {
            std::fs::read_to_string(mode_path(log_path))
                .ok()
                .map(|value| FailureMode::from(value.as_str()))
        })
        .unwrap_or(FailureMode::Normal)
}

fn mode_from_log_path(log_path: &Path) -> Option<FailureMode> {
    let name = log_path.file_name()?.to_str()?;
    [
        "socket-overflow-on-birth",
        "birth-fails",
        "fail-write",
        "fail-enter",
    ]
    .into_iter()
    .find(|mode| name.contains(mode))
    .map(FailureMode::from)
}

impl FailureMode {
    fn birth_fails(self) -> bool {
        matches!(self, Self::SocketOverflowOnBirth | Self::BirthFails)
    }
}

impl From<&str> for FailureMode {
    fn from(value: &str) -> Self {
        match value {
            "fail-write" => Self::FailWrite,
            "fail-enter" => Self::FailEnter,
            "socket-overflow-on-birth" => Self::SocketOverflowOnBirth,
            "birth-fails" => Self::BirthFails,
            _ => Self::Normal,
        }
    }
}

fn merge_list_sessions(scripted: &str, created: &[String]) -> String {
    let mut output = scripted.to_owned();
    for session in created {
        if !scripted.lines().any(|line| line.starts_with(session)) {
            output.push_str(session);
            output.push_str(" [Created 0s ago]\n");
        }
    }
    output
}

fn configuration_value<'a>(configuration: &'a str, key: &str) -> Option<&'a str> {
    configuration.split(',').find_map(|entry| {
        let (candidate, value) = entry.split_once('=')?;
        (candidate == key && !value.is_empty()).then_some(value)
    })
}

fn write_topology_cache(session: &str, workspace_id: &str) {
    if env::var_os("XDG_RUNTIME_DIR").is_none() {
        return;
    }
    let Ok(workspace_id) = rimz::WorkspaceId::parse(workspace_id) else {
        return;
    };
    let Ok(runtime) = rimz::RuntimePaths::for_workspace(workspace_id) else {
        return;
    };
    let path = runtime.lane_path("pane-topology.json");
    let panes = match env::var("RIMZ_TEST_ZELLIJ_TOPOLOGY_PANES")
        .or_else(|_| env::var("RIMZ_TEST_ZELLIJ_LIST_PANES"))
    {
        Ok(raw) => raw,
        Err(_) => return,
    };
    let panes: serde_json::Value = match serde_json::from_str(&panes) {
        Ok(value) => value,
        Err(_) => return,
    };
    let topology = serde_json::json!({
        "session_name": session,
        "produced_at_ms": now_ms(),
        "panes": panes,
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create fake topology dir");
    }
    std::fs::write(
        path,
        serde_json::to_vec(&topology).expect("serialize fake topology"),
    )
    .expect("write fake topology");
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|window| window[0] == flag)
        .map(|window| window[1].as_str())
}

fn write_stdout(line: &str) {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{line}").expect("write zellij trace stdout");
}

fn write_stdout_raw(text: &str) {
    let mut stdout = io::stdout().lock();
    write!(stdout, "{text}").expect("write zellij trace stdout");
}

fn write_stderr(line: &str) {
    let mut stderr = io::stderr().lock();
    writeln!(stderr, "{line}").expect("write zellij trace stderr");
}
