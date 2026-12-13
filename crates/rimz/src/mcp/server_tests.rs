use serde_json::{Map, json};

use super::*;
use crate::mcp::catalog::{StopArgs, TasksArgs};

#[test]
fn data_and_failures_repeat_their_json_as_text_and_text_stays_text() {
    let mut data = Map::new();
    data.insert("path".to_owned(), json!("/notes/a.md"));
    let result = tool_result(Answer::Data(data));
    assert_eq!(result["structuredContent"], json!({"path": "/notes/a.md"}));
    assert_eq!(result["isError"], json!(false));
    let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, result["structuredContent"]);

    let result = tool_result(Answer::Failure(
        Failure::new("no room here").with_hint("start one with rimz"),
    ));
    let expected = json!({"error": "no room here", "hint": "start one with rimz"});
    assert_eq!(result["isError"], json!(true));
    assert_eq!(result["structuredContent"], expected);
    let text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text, expected);
    let result = tool_result(Answer::Failure(Failure::new("bare")));
    assert_eq!(result["structuredContent"], json!({"error": "bare"}));

    let result = tool_result(Answer::Text("0 anchors\n".to_owned()));
    assert_eq!(
        result,
        json!({"content": [{"type": "text", "text": "0 anchors\n"}], "isError": false})
    );
}

struct Flaky;

impl Runner for Flaky {
    fn run(
        &self,
        _tool: &str,
        _raw_arguments: Value,
        call: Call,
        _cancelled: &dyn Fn() -> bool,
    ) -> Answer {
        if let Call::Tasks(_) = call {
            panic!("boom");
        }
        Answer::data(&json!({"notes": []}))
    }
}

#[test]
fn a_call_that_panics_answers_a_failure_and_the_next_call_succeeds() {
    let runner = Flaky;
    assert_eq!(
        run_isolated(
            &runner,
            "tasks",
            json!({}),
            Call::Tasks(TasksArgs { full: false }),
            &|| false,
        ),
        Answer::Failure(Failure::new("the call panicked: boom"))
    );
    let mut notes = Map::new();
    notes.insert("notes".to_owned(), json!([]));
    assert_eq!(
        run_isolated(
            &runner,
            "stop",
            json!({"id": "shell:nightly"}),
            Call::Stop(StopArgs {
                id: "shell:nightly".to_owned()
            }),
            &|| false
        ),
        Answer::Data(notes)
    );
}

#[test]
fn a_stray_stdout_write_lands_on_stderr_not_the_protocol() {
    use std::io::Read;

    let (client, client_end) = nix::unistd::pipe().unwrap();
    let (logs, logs_end) = nix::unistd::pipe().unwrap();
    nix::unistd::dup2_stdout(&client_end).unwrap();
    nix::unistd::dup2_stderr(&logs_end).unwrap();
    drop((client_end, logs_end));

    let mut protocol = take_stdout().unwrap();
    writeln!(io::stdout(), "stray").unwrap();
    io::stdout().flush().unwrap();
    protocol.write_all(b"{\"jsonrpc\":\"2.0\"}\n").unwrap();
    drop(protocol);
    let null = std::fs::File::open("/dev/null").unwrap();
    nix::unistd::dup2_stdout(&null).unwrap();
    nix::unistd::dup2_stderr(&null).unwrap();

    let mut sent = String::new();
    std::fs::File::from(client)
        .read_to_string(&mut sent)
        .unwrap();
    let mut logged = String::new();
    std::fs::File::from(logs)
        .read_to_string(&mut logged)
        .unwrap();
    assert_eq!(sent, "{\"jsonrpc\":\"2.0\"}\n");
    assert_eq!(logged, "stray\n");
}

fn test_server(runner: Arc<dyn Runner>) -> (Arc<Server>, std::fs::File, std::fs::File) {
    let (in_read, in_write) = nix::unistd::pipe().unwrap();
    let (out_read, out_write) = nix::unistd::pipe().unwrap();
    let wording = Wording::built_in();
    let tools: Vec<&'static Tool> = tools_for(&[]).collect();
    let groups = served_groups(&[]);
    let server = Arc::new(Server {
        served: Served {
            listing: tools_list(&tools, &[], &wording),
            instructions: wording.instructions(&groups),
            tools,
            groups,
            wording,
        },
        calls: Calls::default(),
        out: Mutex::new(ProtocolOut::new(Out::Private(std::fs::File::from(
            out_write,
        )))),
        input: std::fs::File::from(in_read),
        runner,
    });
    (
        server,
        std::fs::File::from(in_write),
        std::fs::File::from(out_read),
    )
}

fn read_replies(server: Arc<Server>, mut output: std::fs::File) -> Vec<Value> {
    use std::io::Read;

    drop(server);
    let mut raw = String::new();
    output.read_to_string(&mut raw).unwrap();
    raw.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn malformed_requests_without_a_string_method_get_invalid_request_while_responses_stay_silent() {
    let (server, _in_write, out_read) = test_server(Arc::new(Flaky));
    for message in [
        json!({"jsonrpc": "2.0", "id": 1}),
        json!({"jsonrpc": "2.0", "id": 2, "method": 42}),
        json!({"jsonrpc": "2.0", "method": 42}),
        json!({"jsonrpc": "2.0"}),
        json!({"jsonrpc": "2.0", "result": {}}),
        json!({"jsonrpc": "2.0", "id": 3, "result": {}}),
        json!({"jsonrpc": "2.0", "id": 4, "error": {"code": -1, "message": "x"}}),
        json!({"jsonrpc": "2.0", "id": null, "error": {"code": -1, "message": "x"}}),
        json!({"jsonrpc": "2.0", "id": 5, "method": 42, "result": {}}),
        json!({"jsonrpc": "2.0", "id": 6, "method": "ping"}),
    ] {
        handle(message, &server);
    }
    let replies = read_replies(server, out_read);
    assert_eq!(replies.len(), 7, "{replies:?}");
    assert_eq!(
        (&replies[0]["id"], replies[0]["error"]["code"].as_i64()),
        (&json!(1), Some(INVALID_REQUEST))
    );
    assert_eq!(
        (&replies[1]["id"], replies[1]["error"]["code"].as_i64()),
        (&json!(2), Some(INVALID_REQUEST))
    );
    assert_eq!(
        (&replies[2]["id"], replies[2]["error"]["code"].as_i64()),
        (&Value::Null, Some(INVALID_REQUEST))
    );
    assert_eq!(
        (&replies[3]["id"], replies[3]["error"]["code"].as_i64()),
        (&Value::Null, Some(INVALID_REQUEST))
    );
    assert_eq!(
        (&replies[4]["id"], replies[4]["error"]["code"].as_i64()),
        (&Value::Null, Some(INVALID_REQUEST))
    );
    assert_eq!(
        (&replies[5]["id"], replies[5]["error"]["code"].as_i64()),
        (&json!(5), Some(INVALID_REQUEST))
    );
    assert_eq!(replies[6], json!({"jsonrpc": "2.0", "id": 6, "result": {}}));
}

#[test]
fn cancel_notification_without_request_id_leaves_null_id_call_live() {
    let (server, _in_write, _out_read) = test_server(Arc::new(Flaky));
    let null_seq = server.calls.begin(Value::Null).unwrap();
    let num_seq = server.calls.begin(json!(7)).unwrap();
    for notification in [
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled"}),
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {}}),
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": []}),
    ] {
        handle(notification.clone(), &server);
        assert!(
            server.calls.answerable(null_seq),
            "notification without requestId cancelled a null-id call: {notification}"
        );
        assert!(server.calls.answerable(num_seq));
    }
    handle(
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}}),
        &server,
    );
    assert!(server.calls.answerable(null_seq));
    assert!(!server.calls.answerable(num_seq));
    handle(
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": null}}),
        &server,
    );
    assert!(!server.calls.answerable(null_seq));
}

#[test]
fn close_for_exit_waits_for_in_flight_send_and_suppresses_later_writes() {
    use std::sync::mpsc;

    let (server, _in_write, out_read) = test_server(Arc::new(Flaky));
    let seq = server.calls.begin(json!(1)).unwrap();
    let hold = server.out.lock().unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let closer = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let acquired = server.close_for_exit().is_some();
            done_tx.send(acquired).unwrap();
        })
    };
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while server.calls.answerable(seq) {
        assert!(
            Instant::now() < deadline,
            "close_for_exit did not close calls"
        );
        std::thread::yield_now();
    }
    assert!(
        done_rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "close_for_exit returned while protocol output was locked"
    );
    drop(hold);
    assert!(
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        "close_for_exit did not acquire protocol output after in-flight send finished"
    );
    closer.join().unwrap();

    server.send(&json!({"jsonrpc": "2.0", "id": 1, "result": {}}));
    assert!(
        read_replies(server, out_read).is_empty(),
        "send wrote after close_for_exit"
    );
}

#[test]
fn close_for_exit_returns_after_deadline_when_output_pipe_is_blocked() {
    use std::sync::mpsc;

    assert_eq!(EXIT_OUT_WAIT, Duration::from_secs(1));
    let (server, _in_write, out_read) = test_server(Arc::new(Flaky));
    let seq = server.calls.begin(json!(1)).unwrap();
    let big = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": "x".repeat(2 * 1024 * 1024),
    });
    let sender = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || server.send(&big))
    };
    let lock_deadline = Instant::now() + Duration::from_secs(2);
    while server.out.try_lock().is_ok() {
        assert!(
            Instant::now() < lock_deadline,
            "sender did not block on full output pipe"
        );
        std::thread::sleep(Duration::from_millis(2));
    }

    let bound = Duration::from_millis(60);
    let (done_tx, done_rx) = mpsc::channel();
    let closer = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || {
            let started = Instant::now();
            let acquired = server.close_for_exit_within(bound).is_some();
            let _ = done_tx.send((acquired, started.elapsed()));
        })
    };

    let timed_out = done_rx.recv_timeout(Duration::from_secs(2));
    drop(out_read);
    sender.join().unwrap();
    closer.join().unwrap();

    let (acquired, elapsed) = timed_out.expect("close_for_exit hung past its deadline");
    assert!(
        !acquired,
        "close_for_exit should give up when output stays blocked"
    );
    assert!(
        elapsed >= bound,
        "close_for_exit returned before its bound ({elapsed:?} < {bound:?})"
    );
    assert!(!server.calls.answerable(seq));
}

#[test]
fn read_requests_caps_line_length_and_recovers_on_newline_or_eof() {
    assert_eq!(MAX_REQUEST_BYTES, 16 * 1024 * 1024);

    let limit = 64;
    let exact_ping = format!(
        "{:>width$}",
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        width = limit
    );
    assert_eq!(exact_ping.len(), limit);
    let oversized_ping = format!(" {exact_ping}");
    assert_eq!(oversized_ping.len(), limit + 1);

    let (server, mut in_write, out_read) = test_server(Arc::new(Flaky));
    let reader = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || read_requests_with_limit(&server, limit))
    };
    write!(
        in_write,
        "{exact_ping}\n{oversized_ping}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}}\n"
    )
    .unwrap();
    let multi_chunk = vec![b'x'; 24 * 1024];
    in_write.write_all(&multi_chunk).unwrap();
    in_write
        .write_all(b"\n{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n")
        .unwrap();
    in_write.write_all(oversized_ping.as_bytes()).unwrap();
    drop(in_write);
    reader.join().unwrap().unwrap();

    let replies = read_replies(server, out_read);
    assert_eq!(replies.len(), 6, "{replies:?}");
    assert_eq!(replies[0], json!({"jsonrpc": "2.0", "id": 1, "result": {}}));
    assert_eq!(
        (&replies[1]["id"], replies[1]["error"]["code"].as_i64()),
        (&Value::Null, Some(INVALID_REQUEST))
    );
    assert_eq!(replies[2], json!({"jsonrpc": "2.0", "id": 2, "result": {}}));
    assert_eq!(
        (&replies[3]["id"], replies[3]["error"]["code"].as_i64()),
        (&Value::Null, Some(INVALID_REQUEST))
    );
    assert_eq!(replies[4], json!({"jsonrpc": "2.0", "id": 3, "result": {}}));
    assert_eq!(
        (&replies[5]["id"], replies[5]["error"]["code"].as_i64()),
        (&Value::Null, Some(INVALID_REQUEST))
    );

    let (server, mut in_write, out_read) = test_server(Arc::new(Flaky));
    in_write.write_all(exact_ping.as_bytes()).unwrap();
    drop(in_write);
    read_requests_with_limit(&server, limit).unwrap();
    assert_eq!(
        read_replies(server, out_read),
        vec![json!({"jsonrpc": "2.0", "id": 1, "result": {}})]
    );
}

#[test]
fn read_requests_holds_build_swap_while_discarding_oversized_line() {
    use std::io::{BufRead, BufReader};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct SwapWatcher {
        armed: Arc<AtomicBool>,
        armed_polls: Arc<AtomicUsize>,
        rechecks: Arc<AtomicUsize>,
    }

    impl Runner for SwapWatcher {
        fn run(
            &self,
            _tool: &str,
            _raw_arguments: Value,
            _call: Call,
            _cancelled: &dyn Fn() -> bool,
        ) -> Answer {
            Answer::data(&json!({}))
        }

        fn poll_build(&self, _now: Instant) -> Option<PathBuf> {
            if self.armed.load(Ordering::Acquire) {
                self.armed_polls.fetch_add(1, Ordering::AcqRel);
                Some(PathBuf::from("/nonexistent-rimz-build"))
            } else {
                None
            }
        }

        fn next_build_poll(&self) -> Option<Instant> {
            Some(Instant::now() + Duration::from_millis(5))
        }

        fn recheck_build(&self) -> Option<PathBuf> {
            self.rechecks.fetch_add(1, Ordering::AcqRel);
            None
        }
    }

    let armed = Arc::new(AtomicBool::new(false));
    let armed_polls = Arc::new(AtomicUsize::new(0));
    let rechecks = Arc::new(AtomicUsize::new(0));
    let runner = Arc::new(SwapWatcher {
        armed: Arc::clone(&armed),
        armed_polls: Arc::clone(&armed_polls),
        rechecks: Arc::clone(&rechecks),
    });
    let (server, mut in_write, out_read) = test_server(runner);
    let mut out_lines = BufReader::new(out_read);
    let reader = {
        let server = Arc::clone(&server);
        std::thread::spawn(move || read_requests_with_limit(&server, 64))
    };

    let mut initial = b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"ping\"}\n".to_vec();
    initial.extend(std::iter::repeat_n(b'x', 100));
    in_write.write_all(&initial).unwrap();
    in_write.flush().unwrap();

    let mut line = String::new();
    out_lines.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({"jsonrpc": "2.0", "id": 0, "result": {}})
    );

    armed.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    while armed_polls.load(Ordering::Acquire) < 2 {
        assert!(Instant::now() < deadline, "build poll loop did not advance");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        rechecks.load(Ordering::Acquire),
        0,
        "recheck_build fired while discarding an oversized line"
    );

    in_write
        .write_all(b"\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
        .unwrap();
    in_write.flush().unwrap();

    line.clear();
    out_lines.read_line(&mut line).unwrap();
    let err_reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        (&err_reply["id"], err_reply["error"]["code"].as_i64()),
        (&Value::Null, Some(INVALID_REQUEST))
    );
    line.clear();
    out_lines.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({"jsonrpc": "2.0", "id": 1, "result": {}})
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while rechecks.load(Ordering::Acquire) == 0 {
        assert!(
            Instant::now() < deadline,
            "recheck_build did not resume after oversized line ended"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    drop(in_write);
    reader.join().unwrap().unwrap();
}
