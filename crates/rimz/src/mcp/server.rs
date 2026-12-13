use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::catalog::{
    Call, Capability, LoadMode, SERVER_NAME, Tool, served_groups, tools_for, tools_list,
};
use super::runner::{Answer, Failure, Runner};
use super::wording::Wording;

const PROTOCOL_VERSIONS: [&str; 2] = ["2025-06-18", "2025-11-25"];
const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

const FOLLOWED_ENV: &str = "RIMZ_MCP_FOLLOWED";

const QUIET_POLL: Duration = Duration::from_millis(50);
const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
const EXIT_OUT_WAIT: Duration = Duration::from_secs(1);
const EXIT_OUT_POLL: Duration = Duration::from_millis(5);

#[derive(Debug, thiserror::Error)]
pub enum ServeErr {
    #[error("reading the client's requests: {0}")]
    Read(#[source] std::io::Error),
}

pub fn serve(
    only: &[Capability],
    modes: &[(Capability, LoadMode)],
    runner: Arc<dyn Runner>,
) -> Result<(), ServeErr> {
    let followed = crate::utils::env::process::var(FOLLOWED_ENV)
        .is_ok_and(|pid| pid == std::process::id().to_string());
    if followed {
        crate::child_process::reap_inherited_children();
    }
    let out = protocol_out();
    let input = take_stdin().map_err(ServeErr::Read)?;
    let wording = Wording::read_home();
    for warning in wording.warnings() {
        tracing::warn!("rimz mcp serve: {warning}");
    }
    let tools: Vec<&'static Tool> = tools_for(only).collect();
    let groups = served_groups(only);
    let server = Arc::new(Server {
        served: Served {
            listing: tools_list(&tools, modes, &wording),
            instructions: wording.instructions(&groups),
            tools,
            groups,
            wording,
        },
        calls: Calls::default(),
        out: Mutex::new(ProtocolOut::new(out)),
        input,
        runner,
    });
    let signal_server = Arc::clone(&server);
    let signals = vec![signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM];
    if let Err(err) = crate::child_process::register_signal_wake(signals, move |_| {
        let _out = signal_server.close_for_exit();
        std::process::exit(0);
    }) {
        tracing::warn!(%err, "rimz mcp serve: SIGINT and SIGTERM will not end the server");
    }
    if followed {
        server.send(&json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }));
    }
    let result = read_requests(&server);
    drop(server.close_for_exit());
    result
}

struct Server {
    served: Served,
    calls: Calls,
    out: Mutex<ProtocolOut>,
    input: std::fs::File,
    runner: Arc<dyn Runner>,
}

struct ProtocolOut {
    writer: Out,
    closed: bool,
}

impl ProtocolOut {
    fn new(writer: Out) -> Self {
        Self {
            writer,
            closed: false,
        }
    }
}

struct Served {
    tools: Vec<&'static Tool>,
    groups: Vec<Capability>,
    listing: Value,
    instructions: String,
    wording: Wording,
}

enum Out {
    Private(std::fs::File),
    Shared(io::Stdout),
}

impl Write for Out {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Private(file) => file.write(buf),
            Self::Shared(stdout) => stdout.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Private(file) => file.flush(),
            Self::Shared(stdout) => stdout.flush(),
        }
    }
}

fn protocol_out() -> Out {
    match take_stdout() {
        Ok(private) => Out::Private(private),
        Err(err) => {
            tracing::warn!(
                %err,
                "rimz mcp serve: the protocol shares stdout; a stray write can break it"
            );
            Out::Shared(io::stdout())
        }
    }
}

fn take_stdout() -> io::Result<std::fs::File> {
    use std::os::fd::AsFd;

    let mut stdout = io::stdout().lock();
    stdout.flush()?;
    let private = stdout.as_fd().try_clone_to_owned()?;
    nix::unistd::dup2_stdout(io::stderr()).map_err(io::Error::from)?;
    Ok(std::fs::File::from(private))
}

fn take_stdin() -> io::Result<std::fs::File> {
    use std::os::fd::AsFd;

    let private = std::fs::File::from(io::stdin().as_fd().try_clone_to_owned()?);
    if let Err(err) = null_stdin() {
        tracing::warn!(
            %err,
            "rimz mcp serve: descriptor 0 stays the protocol's; a tool reading stdin can take requests"
        );
    }
    Ok(private)
}

fn null_stdin() -> io::Result<()> {
    let null = std::fs::File::open("/dev/null")?;
    nix::unistd::dup2_stdin(&null).map_err(io::Error::from)
}

fn read_requests(server: &Arc<Server>) -> Result<(), ServeErr> {
    read_requests_with_limit(server, MAX_REQUEST_BYTES)
}

fn read_requests_with_limit(
    server: &Arc<Server>,
    max_request_bytes: usize,
) -> Result<(), ServeErr> {
    let mut stdin = &server.input;
    let runner = server.runner.as_ref();
    let mut unread = Vec::new();
    let mut discarding_oversized = false;
    let mut chunk = [0; 8192];
    let mut build_moved = false;
    let oversized_error = format!("request exceeds {max_request_bytes} bytes");
    loop {
        build_moved |= runner.poll_build(Instant::now()).is_some();
        if build_moved && !discarding_oversized && unread.is_empty() && server.calls.idle() {
            build_moved = false;
            if let Some(target) = runner.recheck_build() {
                let err = server.replace(&target);
                tracing::warn!(%err, "rimz mcp serve: could not follow the room's build; serving on");
            }
        }
        let wait = if build_moved {
            Some(QUIET_POLL)
        } else {
            runner
                .next_build_poll()
                .map(|due| due.saturating_duration_since(Instant::now()))
        };
        if !readable(stdin, wait).map_err(ServeErr::Read)? {
            continue;
        }
        let read = match stdin.read(&mut chunk) {
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(ServeErr::Read(err)),
        };
        if read == 0 {
            if discarding_oversized {
                server.send_error(&Value::Null, INVALID_REQUEST, &oversized_error);
            } else {
                handle_line(&unread, server);
            }
            return Ok(());
        }
        let mut rest = &chunk[..read];
        while !rest.is_empty() {
            if discarding_oversized {
                match rest.iter().position(|byte| *byte == b'\n') {
                    Some(end) => {
                        discarding_oversized = false;
                        server.send_error(&Value::Null, INVALID_REQUEST, &oversized_error);
                        rest = &rest[end + 1..];
                    }
                    None => break,
                }
            } else if let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
                if unread.len().saturating_add(end) > max_request_bytes {
                    unread = Vec::new();
                    server.send_error(&Value::Null, INVALID_REQUEST, &oversized_error);
                } else if unread.is_empty() {
                    handle_line(&rest[..end], server);
                } else {
                    unread.extend_from_slice(&rest[..end]);
                    handle_line(&unread, server);
                    unread = Vec::new();
                }
                rest = &rest[end + 1..];
            } else if unread.len().saturating_add(rest.len()) > max_request_bytes {
                unread = Vec::new();
                discarding_oversized = true;
                break;
            } else {
                unread.extend_from_slice(rest);
                break;
            }
        }
    }
}

fn readable(stdin: &std::fs::File, wait: Option<Duration>) -> io::Result<bool> {
    use std::os::fd::AsFd;

    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

    let timeout = wait.map_or(PollTimeout::NONE, |wait| {
        PollTimeout::try_from(wait).unwrap_or(PollTimeout::MAX)
    });
    match poll(
        &mut [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)],
        timeout,
    ) {
        Ok(ready) => Ok(ready > 0),
        Err(nix::errno::Errno::EINTR) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn handle_line(line: &[u8], server: &Arc<Server>) {
    if line.iter().all(u8::is_ascii_whitespace) {
        return;
    }
    match serde_json::from_slice::<Value>(line) {
        Ok(message) => handle(message, server),
        Err(err) => server.send_error(&Value::Null, PARSE_ERROR, &format!("parse error: {err}")),
    }
}

fn handle(message: Value, server: &Arc<Server>) {
    let Value::Object(mut message) = message else {
        return server.send_error(&Value::Null, INVALID_REQUEST, "a request is a JSON object");
    };
    let id = message.remove("id");
    let params = message.remove("params").unwrap_or(Value::Null);
    let method = match message.get("method") {
        Some(Value::String(method)) => method.as_str(),
        None if id.is_some()
            && (message.contains_key("result") || message.contains_key("error")) =>
        {
            return;
        }
        _ => {
            return server.send_error(
                id.as_ref().unwrap_or(&Value::Null),
                INVALID_REQUEST,
                "a request needs a string `method`",
            );
        }
    };
    let Some(id) = id else {
        if method == "notifications/cancelled"
            && let Some(request_id) = params.get("requestId")
        {
            server.calls.cancel(request_id);
        }
        return;
    };
    let served = &server.served;
    match method {
        "initialize" => server.send_result(&id, initialize(&params, &served.instructions)),
        "ping" => server.send_result(&id, json!({})),
        "tools/list" => server.send_result(&id, served.listing.clone()),
        "tools/call" => call(id, params, server),
        _ => server.send_error(
            &id,
            METHOD_NOT_FOUND,
            &format!("method not found: {method}"),
        ),
    }
}

fn initialize(params: &Value, instructions: &str) -> Value {
    let asked = params["protocolVersion"].as_str();
    let version = asked
        .filter(|asked| PROTOCOL_VERSIONS.contains(asked))
        .unwrap_or(LATEST_PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": true } },
        "serverInfo": { "name": SERVER_NAME, "version": crate::build_id::VERSION },
        "instructions": instructions,
    })
}

fn call(id: Value, mut params: Value, server: &Arc<Server>) {
    let name = params["name"].as_str().unwrap_or_default();
    let Some(tool) = server.served.tools.iter().find(|tool| tool.name == name) else {
        return server.send_error(&id, INVALID_PARAMS, &format!("unknown tool: {name:?}"));
    };
    let arguments = match params["arguments"].take() {
        Value::Null => json!({}),
        arguments => arguments,
    };
    let raw_arguments = arguments.clone();
    let call = match tool.call(arguments) {
        Ok(call) => call,
        Err(failure) => return server.send_result(&id, tool_result(Answer::Failure(failure))),
    };
    if let Call::Guide(guide_args) = call {
        return server.send_result(&id, tool_result(guide(&server.served, &guide_args.name)));
    }
    let Some(seq) = server.calls.begin(id.clone()) else {
        return;
    };
    let tool_name = tool.name;
    let spawned = std::thread::Builder::new()
        .name("rimz-mcp-call".to_owned())
        .spawn({
            let (id, server) = (id.clone(), Arc::clone(server));
            move || {
                let cancelled = || !server.calls.answerable(seq);
                let answer = run_isolated(
                    server.runner.as_ref(),
                    tool_name,
                    raw_arguments,
                    call,
                    &cancelled,
                );
                if server.calls.answerable(seq) {
                    server.send_result(&id, tool_result(answer));
                }
                server.calls.end(seq);
            }
        });
    if let Err(err) = spawned {
        if server.calls.answerable(seq) {
            let failure = Failure::new(format!("could not start the call: {err}"));
            server.send_result(&id, tool_result(Answer::Failure(failure)));
        }
        server.calls.end(seq);
    }
}

fn run_isolated(
    runner: &dyn Runner,
    tool: &str,
    raw_arguments: Value,
    call: Call,
    cancelled: &dyn Fn() -> bool,
) -> Answer {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runner.run(tool, raw_arguments, call, cancelled)
    }))
    .unwrap_or_else(|panic| {
        let reason = panic
            .downcast_ref::<&str>()
            .map(|reason| (*reason).to_owned())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "no message".to_owned());
        Answer::Failure(Failure::new(format!("the call panicked: {reason}")))
    })
}

fn guide(served: &Served, name: &str) -> Answer {
    match served.wording.guide(&served.groups, name) {
        Ok(text) => Answer::Text(text.to_owned()),
        Err(guides) => Answer::Failure(
            Failure::new(format!("no guide {name:?}"))
                .with_hint(format!("this launch has: {}", guides.join(", "))),
        ),
    }
}

fn tool_result(answer: Answer) -> Value {
    let (structured, is_error) = match answer {
        Answer::Text(text) => {
            return json!({ "content": [{ "type": "text", "text": text }], "isError": false });
        }
        Answer::Data(map) => (Value::Object(map), false),
        Answer::Failure(failure) => (failure.into_value(), true),
    };
    json!({
        "content": [{ "type": "text", "text": structured.to_string() }],
        "structuredContent": structured,
        "isError": is_error,
    })
}

#[derive(Default)]
struct Calls {
    state: Mutex<CallsState>,
}

#[derive(Default)]
struct CallsState {
    closed: bool,
    next: u64,
    live: HashMap<u64, LiveCall>,
}

struct LiveCall {
    id: Value,
    cancelled: bool,
}

impl Calls {
    fn lock(&self) -> MutexGuard<'_, CallsState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn begin(&self, id: Value) -> Option<u64> {
        let mut state = self.lock();
        if state.closed {
            return None;
        }
        state.next += 1;
        let seq = state.next;
        state.live.insert(
            seq,
            LiveCall {
                id,
                cancelled: false,
            },
        );
        Some(seq)
    }

    fn answerable(&self, seq: u64) -> bool {
        let state = self.lock();
        !state.closed && state.live.get(&seq).is_some_and(|call| !call.cancelled)
    }

    fn end(&self, seq: u64) {
        self.lock().live.remove(&seq);
    }

    fn idle(&self) -> bool {
        self.lock().live.is_empty()
    }

    fn cancel(&self, id: &Value) {
        let mut state = self.lock();
        for call in state.live.values_mut().filter(|call| &call.id == id) {
            call.cancelled = true;
        }
    }

    fn close(&self) {
        self.lock().closed = true;
    }
}

impl Server {
    fn replace(&self, target: &Path) -> io::Error {
        use std::os::unix::process::CommandExt;

        let out = self
            .out
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if out.closed {
            return io::Error::new(io::ErrorKind::BrokenPipe, "protocol output closed");
        }
        let handed = self.hand_over(&out.writer);
        let err = match handed {
            Ok(()) => crate::child_process::command(target)
                .args(crate::utils::env::process::args_os().skip(1))
                .env(FOLLOWED_ENV, std::process::id().to_string())
                .exec(),
            Err(err) => err,
        };
        if matches!(out.writer, Out::Private(_))
            && let Err(stuck) = nix::unistd::dup2_stdout(io::stderr())
        {
            tracing::warn!(%stuck, "rimz mcp serve: descriptor 1 stays the protocol's");
        }
        if let Err(stuck) = null_stdin() {
            tracing::warn!(%stuck, "rimz mcp serve: descriptor 0 stays the protocol's");
        }
        err
    }

    fn hand_over(&self, out: &Out) -> io::Result<()> {
        if let Out::Private(private) = out {
            nix::unistd::dup2_stdout(private)?;
        }
        nix::unistd::dup2_stdin(&self.input)?;
        Ok(())
    }

    fn close_for_exit(&self) -> Option<MutexGuard<'_, ProtocolOut>> {
        self.close_for_exit_within(EXIT_OUT_WAIT)
    }

    fn close_for_exit_within(&self, wait: Duration) -> Option<MutexGuard<'_, ProtocolOut>> {
        self.calls.close();
        let deadline = Instant::now() + wait;
        loop {
            match self.out.try_lock() {
                Ok(mut out) => {
                    out.closed = true;
                    return Some(out);
                }
                Err(TryLockError::Poisoned(err)) => {
                    let mut out = err.into_inner();
                    out.closed = true;
                    return Some(out);
                }
                Err(TryLockError::WouldBlock) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return None;
                    }
                    std::thread::sleep(remaining.min(EXIT_OUT_POLL));
                }
            }
        }
    }

    fn send_result(&self, id: &Value, result: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn send_error(&self, id: &Value, code: i64, message: &str) {
        self.send(
            &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        );
    }

    fn send(&self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        let mut out = self
            .out
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if out.closed {
            return;
        }
        if let Err(err) = out
            .writer
            .write_all(line.as_bytes())
            .and_then(|()| out.writer.flush())
        {
            tracing::debug!(%err, "rimz mcp serve: the client stopped reading");
        }
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
