//! Hidden host-side relay child spawned by `rimz agents exec` for each client
//! connection arriving on `RIMZ_HOST_RELAY`.

#[cfg(target_os = "linux")]
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::{Arc, Mutex, mpsc};

#[cfg(target_os = "linux")]
use anyhow::Context as _;
use anyhow::Result;
use clap::Args;

#[cfg(target_os = "linux")]
use rimz::sandbox::relay::{
    CLIENT_PROTOCOL_VERSION, ClientFrame, ClientHello, ClientRequest, ForwardedInit, HelloStatus,
    McpAnswerWire, McpOneShotRequest, ServerFrame, ServerHello, WRAPPER_EDGE_VERSION,
    WrapperContext, build_host_env,
};
#[cfg(target_os = "linux")]
use rimz::sandbox::{TmpView, VerifyOutcomeWire, VerifyReplyWire, VerifyRequestWire};

#[derive(Debug, Args)]
pub(super) struct HostRelayArgs {
    #[arg(long)]
    version: u32,
    #[arg(long)]
    context: String,
}

pub(super) fn run(args: HostRelayArgs) -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = args;
        anyhow::bail!("host relay is unavailable on this platform");
    }
    #[cfg(target_os = "linux")]
    run_linux(args)
}

#[cfg(target_os = "linux")]
fn write_json_line(stream: &mut impl io::Write, value: &impl serde::Serialize) -> io::Result<()> {
    let line = serde_json::to_string(value).map_err(io::Error::other)?;
    writeln!(stream, "{line}")?;
    stream.flush()
}

#[cfg(target_os = "linux")]
fn send_frame(
    writer: &Arc<Mutex<std::os::unix::net::UnixStream>>,
    frame: &ServerFrame,
) -> io::Result<()> {
    let mut guard = writer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    write_json_line(&mut *guard, frame)
}

#[cfg(target_os = "linux")]
fn send_signal_to_group(pgid: u32, signal: nix::sys::signal::Signal) {
    if let Ok(raw) = i32::try_from(pgid) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(raw), signal);
    }
}

/// Process-group handle cleared before the leader is reaped so neither
/// post-exit EOF (`SIGHUP`) nor a late interrupt (`SIGINT`) can reach
/// lingering members or a reused pgid.
#[cfg(target_os = "linux")]
struct RunningGroup {
    pgid: Mutex<Option<u32>>,
}

#[cfg(target_os = "linux")]
impl RunningGroup {
    fn new(pid: u32) -> Self {
        Self {
            pgid: Mutex::new(Some(pid)),
        }
    }

    fn mark_exited(&self) {
        let mut guard = self
            .pgid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    fn signal(&self, signal: nix::sys::signal::Signal) -> bool {
        self.signal_with(signal, send_signal_to_group)
    }

    fn signal_with(
        &self,
        signal: nix::sys::signal::Signal,
        send: impl FnOnce(u32, nix::sys::signal::Signal),
    ) -> bool {
        let guard = self
            .pgid
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pgid) = *guard else {
            return false;
        };
        send(pgid, signal);
        true
    }
}

/// Wait for `child` to exit without reaping it yet (`WNOWAIT`), clear
/// `running` while the PID is still reserved as a zombie, then reap `child`.
#[cfg(target_os = "linux")]
fn wait_and_disarm(
    child: &mut std::process::Child,
    running: &RunningGroup,
) -> io::Result<std::process::ExitStatus> {
    if let Ok(raw) = i32::try_from(child.id()) {
        let pid = nix::unistd::Pid::from_raw(raw);
        let flags = nix::sys::wait::WaitPidFlag::WEXITED | nix::sys::wait::WaitPidFlag::WNOWAIT;
        loop {
            match nix::sys::wait::waitid(nix::sys::wait::Id::Pid(pid), flags) {
                Ok(_) => break,
                Err(nix::errno::Errno::EINTR) => continue,
                Err(_) => break,
            }
        }
    }
    running.mark_exited();
    child.wait()
}

#[cfg(target_os = "linux")]
fn run_linux(args: HostRelayArgs) -> Result<()> {
    use std::os::unix::net::UnixStream;

    // A parked wrapper's accept thread inherits the wrapper's blocked
    // SIGHUP/SIGTERM/SIGINT mask; restore the default delivery mask before
    // spawning forwarded children so client SIGINT/SIGHUP reaches them.
    rimz::child_process::CleanupSignalMask::unblock()
        .context("unblocking cleanup signals in host-relay")?;

    let fd = rustix::io::fcntl_dupfd_cloexec(io::stdin(), 0)
        .context("duplicating host-relay socket fd")?;
    let stream = UnixStream::from(fd);
    let write_stream = stream
        .try_clone()
        .context("cloning host-relay write stream")?;
    let writer = Arc::new(Mutex::new(write_stream));
    let mut reader = BufReader::new(stream);

    // Parse wrapper context loosely first so an unknown version still extracts
    // `agent_handle` for the version-mismatch refusal.
    let raw_ctx: serde_json::Value = serde_json::from_str(&args.context).unwrap_or_default();
    let ctx_version = raw_ctx
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let ctx_handle = raw_ctx
        .get("agent_handle")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    // Read ClientHello; immediate EOF is a liveness probe (e.g. `rimz gc`).
    let mut hello_line = String::new();
    if reader.read_line(&mut hello_line)? == 0 {
        return Ok(());
    }
    let raw_hello: serde_json::Value = serde_json::from_str(hello_line.trim()).unwrap_or_default();
    let client_version = raw_hello
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());

    if args.version != WRAPPER_EDGE_VERSION
        || ctx_version != Some(WRAPPER_EDGE_VERSION)
        || client_version != Some(CLIENT_PROTOCOL_VERSION)
    {
        let mut guard = writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = write_json_line(
            &mut *guard,
            &ServerHello {
                v: CLIENT_PROTOCOL_VERSION,
                status: HelloStatus::VersionMismatch { handle: ctx_handle },
            },
        );
        return Ok(());
    }

    let context: WrapperContext = match serde_json::from_str(&args.context) {
        Ok(ctx) => ctx,
        Err(_) => {
            let mut guard = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = write_json_line(
                &mut *guard,
                &ServerHello {
                    v: CLIENT_PROTOCOL_VERSION,
                    status: HelloStatus::VersionMismatch { handle: ctx_handle },
                },
            );
            return Ok(());
        }
    };
    let hello: ClientHello = match serde_json::from_str(hello_line.trim()) {
        Ok(hello) => hello,
        Err(_) => {
            let mut guard = writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = write_json_line(
                &mut *guard,
                &ServerHello {
                    v: CLIENT_PROTOCOL_VERSION,
                    status: HelloStatus::VersionMismatch {
                        handle: context.agent_handle.clone(),
                    },
                },
            );
            return Ok(());
        }
    };

    {
        let mut guard = writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write_json_line(
            &mut *guard,
            &ServerHello {
                v: CLIENT_PROTOCOL_VERSION,
                status: HelloStatus::Ok,
            },
        )?;
    }

    match hello.request {
        ClientRequest::Cli {
            argv,
            cwd,
            env,
            ignore_hangup,
        } => serve_cli(reader, writer, &context, argv, cwd, env, ignore_hangup),
        ClientRequest::Mcp {
            tool,
            arguments,
            start_dir,
            pinned_room,
            cwd,
            env,
            ignore_hangup,
        } => serve_mcp(
            reader,
            writer,
            &context,
            tool,
            arguments,
            start_dir,
            pinned_room,
            cwd,
            env,
            ignore_hangup,
        ),
    }
}

#[cfg(target_os = "linux")]
fn serve_cli(
    mut reader: BufReader<std::os::unix::net::UnixStream>,
    writer: Arc<Mutex<std::os::unix::net::UnixStream>>,
    context: &WrapperContext,
    argv: Vec<std::ffi::OsString>,
    cwd: std::path::PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    ignore_hangup: bool,
) -> Result<()> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};

    let spec_ignore_hangup = match crate::cli::check_forwarded_cli_argv(&argv) {
        Ok(allow_hangup) => allow_hangup,
        Err(message) => {
            let _ = send_frame(&writer, &ServerFrame::Error { message });
            let _ = send_frame(&writer, &ServerFrame::Exit { code: 1 });
            if let Ok(guard) = writer.lock() {
                let _ = guard.shutdown(std::net::Shutdown::Both);
            }
            return Ok(());
        }
    };
    let ignore_hangup = ignore_hangup && spec_ignore_hangup;

    let host_env = build_host_env(&env, context);
    let host_cwd = context.caller_view.map_path(&cwd);

    let (mut relay_side, child_side) =
        UnixStream::pair().context("creating host-relay session channel")?;
    rustix::io::fcntl_setfd(&child_side, rustix::io::FdFlags::empty())
        .context("clearing CLOEXEC on forwarded session fd")?;
    write_json_line(
        &mut relay_side,
        &ForwardedInit {
            caller_view: context.caller_view.clone(),
            view_cwd: Some(cwd),
        },
    )
    .context("writing forwarded session init")?;

    let mut cmd = Command::new(rimz::proc::rimz_exe());
    rimz::child_process::clear_env_preserving_coverage(&mut cmd);
    cmd.envs(host_env)
        .current_dir(&host_cwd)
        .arg("--host-relay-fd")
        .arg(child_side.as_raw_fd().to_string())
        .args(argv.iter().skip(1))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            drop(child_side);
            let _ = send_frame(
                &writer,
                &ServerFrame::Error {
                    message: format!("starting host command in {}: {err}", host_cwd.display()),
                },
            );
            let _ = send_frame(&writer, &ServerFrame::Exit { code: 1 });
            return Ok(());
        }
    };
    drop(child_side);

    let running = Arc::new(RunningGroup::new(child.id()));
    let mut child_stdin = child.stdin.take();
    let mut child_stdout = child.stdout.take();
    let mut child_stderr = child.stderr.take();

    let stdout_thread = {
        let writer = writer.clone();
        std::thread::Builder::new()
            .name("host-relay-out".into())
            .spawn(move || {
                let Some(mut out) = child_stdout.take() else {
                    return;
                };
                let mut buf = [0u8; 8192];
                let mut client_alive = true;
                loop {
                    match out.read(&mut buf) {
                        Ok(0) => break,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                        Ok(n) if client_alive => {
                            if send_frame(
                                &writer,
                                &ServerFrame::Stdout {
                                    data: buf[..n].to_vec(),
                                },
                            )
                            .is_err()
                            {
                                // Keep draining the pipe to EOF so a hangup-immune child
                                // never hits EPIPE or stalls on a full pipe buffer.
                                client_alive = false;
                            }
                        }
                        Ok(_) => {}
                    }
                }
            })
            .ok()
    };

    let stderr_thread = {
        let writer = writer.clone();
        std::thread::Builder::new()
            .name("host-relay-err".into())
            .spawn(move || {
                let Some(mut err_pipe) = child_stderr.take() else {
                    return;
                };
                let mut buf = [0u8; 8192];
                let mut client_alive = true;
                loop {
                    match err_pipe.read(&mut buf) {
                        Ok(0) => break,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                        Ok(n) if client_alive => {
                            if send_frame(
                                &writer,
                                &ServerFrame::Stderr {
                                    data: buf[..n].to_vec(),
                                },
                            )
                            .is_err()
                            {
                                client_alive = false;
                            }
                        }
                        Ok(_) => {}
                    }
                }
            })
            .ok()
    };

    let (verify_reply_tx, verify_reply_rx) = mpsc::channel::<Result<VerifyOutcomeWire, String>>();

    let verify_thread = {
        let writer = writer.clone();
        let unit_dir = context.caller_view.temp_unit_dir.clone();
        std::thread::Builder::new()
            .name("host-relay-verify".into())
            .spawn(move || {
                let Ok(mut reply_writer) = relay_side.try_clone() else {
                    return;
                };
                let mut req_reader = BufReader::new(relay_side);
                let mut line = String::new();
                loop {
                    line.clear();
                    match req_reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    let Ok(mut req) = serde_json::from_str::<VerifyRequestWire>(line.trim()) else {
                        break;
                    };
                    if let Some(dir) = &unit_dir {
                        let view = TmpView::for_unit_dir(dir.clone());
                        req.cwd = view.agent_path(&req.cwd);
                    }
                    let outcome = if send_frame(&writer, &ServerFrame::VerifyRequest(req)).is_err()
                    {
                        Err("client disconnected before verify callback".to_owned())
                    } else {
                        verify_reply_rx.recv().unwrap_or_else(|_| {
                            Err("client disconnected before replying to verify callback".to_owned())
                        })
                    };
                    if write_json_line(&mut reply_writer, &VerifyReplyWire { outcome }).is_err() {
                        break;
                    }
                }
            })
            .ok()
    };

    // Write forwarded stdin on a dedicated thread so a child that ignores stdin can never fill
    // its pipe buffer and block `host-relay-in` from delivering `Interrupt` or `VerifyReply`.
    let (stdin_tx, stdin_rx) = mpsc::channel::<Vec<u8>>();
    let mut stdin_tx = Some(stdin_tx);
    let _stdin_thread = std::thread::Builder::new()
        .name("host-relay-stdin".into())
        .spawn(move || {
            let Some(mut stdin) = child_stdin.take() else {
                return;
            };
            while let Ok(data) = stdin_rx.recv() {
                if stdin.write_all(&data).is_err() {
                    break;
                }
            }
        })
        .ok();

    let client_running = running.clone();
    let _client_thread = std::thread::Builder::new()
        .name("host-relay-in".into())
        .spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        drop(stdin_tx);
                        drop(verify_reply_tx);
                        if !ignore_hangup {
                            client_running.signal(nix::sys::signal::Signal::SIGHUP);
                        }
                        break;
                    }
                    Ok(_) => {}
                }
                let Ok(frame) = serde_json::from_str::<ClientFrame>(line.trim()) else {
                    continue;
                };
                match frame {
                    ClientFrame::Stdin { data } => {
                        if let Some(tx) = stdin_tx.as_ref()
                            && tx.send(data).is_err()
                        {
                            stdin_tx = None;
                        }
                    }
                    ClientFrame::StdinEof => {
                        stdin_tx = None;
                    }
                    ClientFrame::Interrupt => {
                        client_running.signal(nix::sys::signal::Signal::SIGINT);
                    }
                    ClientFrame::VerifyReply { outcome } => {
                        let _ = verify_reply_tx.send(outcome);
                    }
                }
            }
        })
        .ok();

    let status =
        wait_and_disarm(&mut child, &running).context("waiting for forwarded host command")?;
    if let Some(handle) = stdout_thread {
        let _ = handle.join();
    }
    if let Some(handle) = stderr_thread {
        let _ = handle.join();
    }
    if let Some(handle) = verify_thread {
        let _ = handle.join();
    }
    let code = status
        .code()
        .unwrap_or_else(|| status.signal().map_or(1, |sig| 128 + sig));
    let _ = send_frame(&writer, &ServerFrame::Exit { code });
    if let Ok(guard) = writer.lock() {
        let _ = guard.shutdown(std::net::Shutdown::Both);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[expect(
    clippy::too_many_arguments,
    reason = "host relay MCP dispatch receives all ClientRequest::Mcp fields directly"
)]
fn serve_mcp(
    mut reader: BufReader<std::os::unix::net::UnixStream>,
    writer: Arc<Mutex<std::os::unix::net::UnixStream>>,
    context: &WrapperContext,
    tool: String,
    arguments: serde_json::Value,
    start_dir: std::path::PathBuf,
    pinned_room: Option<std::path::PathBuf>,
    cwd: std::path::PathBuf,
    env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    ignore_hangup: bool,
) -> Result<()> {
    use std::os::unix::process::CommandExt as _;

    if !rimz::mcp_tools::is_forwarded_tool(&tool) {
        let _ = send_frame(
            &writer,
            &ServerFrame::McpAnswer {
                answer: McpAnswerWire::Failure {
                    error: format!("MCP tool `{tool}` is not forwarded by the host launch relay"),
                    hint: None,
                    extra: serde_json::Map::new(),
                },
            },
        );
        if let Ok(guard) = writer.lock() {
            let _ = guard.shutdown(std::net::Shutdown::Both);
        }
        return Ok(());
    }
    let ignore_hangup = ignore_hangup && tool == "self_molt";

    let host_env = build_host_env(&env, context);
    let host_cwd = context.caller_view.map_path(&cwd);
    let host_start_dir = context.caller_view.map_path(&start_dir);
    let host_pinned_room = pinned_room.map(|p| context.caller_view.map_path(&p));
    let payload = McpOneShotRequest {
        tool,
        arguments,
        start_dir: host_start_dir,
        pinned_room: host_pinned_room,
        caller_view: Some(context.caller_view.clone()),
        view_cwd: Some(start_dir),
    };
    let payload_bytes = serde_json::to_vec(&payload).context("encoding MCP one-shot request")?;

    let mut cmd = Command::new(rimz::proc::rimz_exe());
    rimz::child_process::clear_env_preserving_coverage(&mut cmd);
    cmd.envs(host_env)
        .current_dir(&host_cwd)
        .args(["mcp", "run-one"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let _ = send_frame(
                &writer,
                &ServerFrame::Error {
                    message: format!("starting host MCP runner in {}: {err}", host_cwd.display()),
                },
            );
            return Ok(());
        }
    };
    let running = Arc::new(RunningGroup::new(child.id()));

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload_bytes);
    }

    let client_running = running.clone();
    let _client_thread = std::thread::Builder::new()
        .name("host-relay-mcp-in".into())
        .spawn(move || {
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        if !ignore_hangup {
                            client_running.signal(nix::sys::signal::Signal::SIGHUP);
                        }
                        break;
                    }
                    Ok(_) => {}
                }
                if let Ok(ClientFrame::Interrupt) = serde_json::from_str::<ClientFrame>(line.trim())
                {
                    client_running.signal(nix::sys::signal::Signal::SIGINT);
                }
            }
        })
        .ok();

    let mut child_stderr = child.stderr.take();
    let stderr_thread = std::thread::Builder::new()
        .name("host-relay-mcp-err".into())
        .spawn(move || {
            let mut buf = String::new();
            if let Some(mut err_pipe) = child_stderr.take() {
                let _ = err_pipe.read_to_string(&mut buf);
            }
            buf
        })
        .ok();

    let mut stdout_buf = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout_buf);
    }
    let status = wait_and_disarm(&mut child, &running).context("waiting for host MCP runner")?;
    let stderr_buf = stderr_thread
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    let frame = match serde_json::from_str::<McpAnswerWire>(stdout_buf.trim()) {
        Ok(answer) => ServerFrame::McpAnswer { answer },
        Err(_) => {
            let detail = stderr_buf.trim();
            let message = if detail.is_empty() {
                format!("host MCP runner failed ({status})")
            } else {
                detail.to_owned()
            };
            ServerFrame::Error { message }
        }
    };
    let _ = send_frame(&writer, &frame);
    if let Ok(guard) = writer.lock() {
        let _ = guard.shutdown(std::net::Shutdown::Both);
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use nix::sys::signal::Signal;

    #[test]
    fn running_group_only_signals_while_command_is_alive() {
        let group = RunningGroup::new(4242);
        let mut delivered = Vec::new();
        assert!(group.signal_with(Signal::SIGINT, |pgid, sig| delivered.push((pgid, sig))));
        assert!(group.signal_with(Signal::SIGHUP, |pgid, sig| delivered.push((pgid, sig))));
        assert_eq!(
            delivered,
            vec![(4242, Signal::SIGINT), (4242, Signal::SIGHUP)]
        );

        group.mark_exited();
        assert!(!group.signal_with(Signal::SIGHUP, |pgid, sig| delivered.push((pgid, sig))));
        assert!(!group.signal_with(Signal::SIGINT, |pgid, sig| delivered.push((pgid, sig))));
        assert_eq!(delivered.len(), 2);
    }
}
