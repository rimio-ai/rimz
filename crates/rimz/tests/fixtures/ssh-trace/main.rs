//! `ssh`-shaped trace shim used by `tests/integration/remote_attach.rs`.
//!
//! Appends one line per invocation to the file at `$RIMZ_TEST_SSH_LOG` of the
//! form `argv0\targv1\t...\n`. When `$RIMZ_TEST_SSH_PLAN` names a file, the
//! shim pops that file's first line and exits with it as its status — the
//! scripted exit sequence the reconnect tests drive. A dropped link (`255`)
//! removes the control marker before exiting, leaving the master process
//! alive to model its shutdown window. The `escape` token exits 255 with the
//! marker and master intact, as OpenSSH's `~.` does. A clean detach is `0`;
//! without a plan it exits 0. Tests reach the shim through the `RIMZ_SSH_BIN`
//! override, never PATH.
//! `$RIMZ_TEST_SSH_RAW_TTY` simulates OpenSSH leaving the controlling tty raw;
//! `$RIMZ_TEST_SSH_TTY_STATE_LOG` records whether each attach inherited sane
//! shell flags before that transition. `$RIMZ_TEST_SSH_RAW_DELAY_MS` waits
//! before going raw, and `$RIMZ_TEST_SSH_COOKED_AFTER_MS` restores the shell
//! flags that long after it, logging `cooked` to the state log.
//! `$RIMZ_TEST_SSH_TTY_WRITE` is written to the stdin terminal once it is raw,
//! as a local client drawing on its terminal does.
//! `$RIMZ_TEST_SSH_TTY_NAME_LOG` records the terminal each attach's stdin
//! names, and `$RIMZ_TEST_SSH_PID_FILE` receives the attach's pid.
//! `$RIMZ_TEST_SSH_SIZE_LOG` records each window size stdin reports while
//! stdin is recorded, and `$RIMZ_TEST_SSH_WINCH_LOG` the size stdin reports
//! at each SIGWINCH the shim receives meanwhile.
//! An upload channel (`remote upload` in argv) runs the real receiver
//! `$RIMZ_TEST_SSH_UPLOAD_RIMZ remote upload --dir $RIMZ_TEST_SSH_UPLOAD_DIR`
//! with inherited stdio, and exits 127 as a host without rimz does when
//! either is unset. `$RIMZ_TEST_SSH_UPLOAD_STALL` passes the receiver the
//! header line alone and then holds the stream open until the shim is killed.
//! `$RIMZ_TEST_SSH_STDIN_PLAN` chooses whether each visible attach ignores or
//! records stdin, and `$RIMZ_TEST_SSH_STDIN_LOG` receives the recorded bytes.
//! `$RIMZ_TEST_SSH_SUSPEND` stops the visible client until its process group
//! receives `SIGCONT`, exercising the launcher's job-control mirror.
//! `$RIMZ_TEST_SSH_STDOUT` supplies the visible attach's remote output.
//! `$RIMZ_TEST_SSH_STDERR` supplies the visible attach's diagnostic output.
//! `$RIMZ_TEST_SSH_LATE_OUTPUT` keeps stdout open in a descendant for three seconds.
//! `$RIMZ_TEST_SSH_EXEC_ARGV` runs tab-separated argv with inherited stdio in
//! place of the visible attach's stdin-recording and sleep behavior. Without
//! an exit plan, the shim propagates that command's status like OpenSSH.
//! `$RIMZ_TEST_SSH_MASTER_PLAN` scripts background ControlMaster failures and
//! `$RIMZ_TEST_SSH_MASTER_STDERR` supplies their diagnostic output.
//! `$RIMZ_TEST_SSH_MASTER_DIAL` makes masters without a remaining scripted
//! line dial the hostname and port in `$RIMZ_TEST_SSH_G_FILE`, exiting 255
//! on connection failure instead of publishing readiness.
//! `$RIMZ_TEST_SSH_MASTER_READY_PLAN` controls whether each successful master
//! publishes the control socket marker before parking.
//! `$RIMZ_TEST_SSH_MASTER_EXIT_PLAN` and `$RIMZ_TEST_SSH_MASTER_EXIT_MS`
//! script established ControlMaster exits.
//! `$RIMZ_TEST_SSH_MASTER_EXIT_GATE` holds the master after publishing its
//! control marker until the named file exists, then exits from the master
//! exit plan. It overrides `$RIMZ_TEST_SSH_MASTER_EXIT_MS`; without either,
//! an established master parks forever.
//! `$RIMZ_TEST_CONTROL_CHECK_DELAY_MS` delays each `ssh -O check` answer.
//! `$RIMZ_TEST_SSH_PATH_PREFLIGHT_PLAN` scripts remote `test -d` probes.
//! `$RIMZ_TEST_SSH_WEB_PREP_PLAN` scripts web-prep exits, overriding
//! `$RIMZ_TEST_SSH_WEB_PREP_STATUS`. `$RIMZ_TEST_SSH_TUNNEL_PLAN` scripts web
//! tunnel/control-forward exits; without it a control-forward exits 0 at once.
//! `$RIMZ_TEST_SSH_TUNNEL_READY_GATE` holds a control-forward scripted by
//! `$RIMZ_TEST_SSH_TUNNEL_PLAN` until its named file exists, then exits from
//! that plan.
//! `$RIMZ_TEST_SSH_TUNNEL_EXIT_GATE` holds a direct tunnel after binding its
//! listener until the named file exists, then exits from the tunnel plan.
//! All three gates ignore file contents and wait without a deadline.
//! `$RIMZ_TEST_SSH_TUNNEL_LISTEN` binds the direct tunnel's forwarded port.
//! `$RIMZ_TEST_SSH_TUNNEL_HTTP_LOG` also binds it and logs HTTP requests,
//! serving stub HTTP and WebSocket responses.
//! `$RIMZ_TEST_PROBE_OPEN_URLS` lists space-separated URLs the probe stream
//! sends as open lines, once, after the first probe that says it opens URLs.

use std::env;
use std::fs::OpenOptions;
use std::io::{BufRead, Read, Write};

fn main() {
    let log_path = env::var_os("RIMZ_TEST_SSH_LOG").expect("RIMZ_TEST_SSH_LOG unset");
    let argv = env::args().collect::<Vec<_>>();
    let mut line = argv.join("\t");
    line.push('\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .expect("open trace log");
    file.write_all(line.as_bytes()).expect("write trace line");

    if is_config_query(&argv) {
        exit_config_query();
    }

    if is_control_check(&argv) {
        exit_control_check(&argv);
    }

    if is_forward_control(&argv) {
        if env::var_os("RIMZ_TEST_SSH_TUNNEL_PLAN").is_some() {
            run_web_control_forward();
        }
        return;
    }

    if is_path_preflight(&argv) {
        exit_from_plan("RIMZ_TEST_SSH_PATH_PREFLIGHT_PLAN");
    }

    if argv.iter().any(|arg| arg.contains("remote upload")) {
        run_upload_receiver();
    }

    if argv
        .iter()
        .any(|arg| arg.contains("remote link-stats ingest"))
    {
        record_probe_before_master_if_needed();
        ack_probe_stream();
        return;
    }

    if argv.iter().any(|arg| arg.contains("rimz web open")) {
        exit_web_prep();
    }

    if argv.iter().any(|arg| arg == "-M") {
        run_control_master(&argv);
    }

    if argv.iter().any(|arg| arg == "-N") {
        run_web_tunnel(&argv);
    }

    publish_control_master_if_requested(&argv);
    wait_for_probe_if_requested(&log_path);
    record_attach_identity_if_requested();
    record_and_enter_raw_tty_if_requested();
    write_tty_if_requested();
    if let Ok(stdout) = env::var("RIMZ_TEST_SSH_STDOUT") {
        let mut stream = std::io::stdout().lock();
        stream
            .write_all(stdout.as_bytes())
            .expect("write attach stdout");
        stream.flush().expect("flush attach stdout");
    }
    if let Ok(stderr) = env::var("RIMZ_TEST_SSH_STDERR") {
        let mut stream = std::io::stderr().lock();
        stream
            .write_all(stderr.as_bytes())
            .expect("write attach stderr");
        stream.flush().expect("flush attach stderr");
    }
    if env::var_os("RIMZ_TEST_SSH_LATE_OUTPUT").is_some() {
        #[expect(
            clippy::zombie_processes,
            reason = "the fixture exits immediately; the orphan deliberately retains stdout for the drain-bound test"
        )]
        std::process::Command::new("sh")
            .args(["-c", "sleep 3; printf LATE-OLD-ATTACH"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("hold attach stdout after exit");
    }

    if let Ok(exec_argv) = env::var("RIMZ_TEST_SSH_EXEC_ARGV") {
        let mut exec_argv = exec_argv.split('\t');
        let program = exec_argv.next().expect("exec argv has program");
        let status = std::process::Command::new(program)
            .args(exec_argv)
            .status()
            .expect("run visible attach command");
        if env::var_os("RIMZ_TEST_SSH_PLAN").is_some() {
            exit_attach_from_plan(&argv);
        }
        std::process::exit(status.code().unwrap_or(1));
    }

    suspend_if_requested();

    let recorded_stdin = record_stdin_if_requested();
    if !recorded_stdin
        && let Ok(ms) = env::var("RIMZ_TEST_SSH_SLEEP_MS")
        && let Ok(ms) = ms.parse::<u64>()
    {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }

    exit_attach_from_plan(&argv);
}

#[cfg(unix)]
fn suspend_if_requested() {
    if env::var_os("RIMZ_TEST_SSH_SUSPEND").is_some() {
        nix::sys::signal::raise(nix::sys::signal::Signal::SIGTSTP).expect("suspend ssh trace");
    }
}

#[cfg(not(unix))]
fn suspend_if_requested() {}

#[cfg(unix)]
fn record_and_enter_raw_tty_if_requested() {
    use nix::sys::termios::{self, InputFlags, LocalFlags, OutputFlags, SetArg};

    let state_log = env::var_os("RIMZ_TEST_SSH_TTY_STATE_LOG");
    let enter_raw = env::var_os("RIMZ_TEST_SSH_RAW_TTY").is_some();
    if state_log.is_none() && !enter_raw {
        return;
    }
    let stdin = std::io::stdin();
    let mut settings = termios::tcgetattr(&stdin).expect("read ssh trace tty state");
    if let Some(path) = state_log {
        let sane = settings.input_flags.contains(InputFlags::ICRNL)
            && settings
                .output_flags
                .contains(OutputFlags::OPOST | OutputFlags::ONLCR)
            && settings
                .local_flags
                .contains(LocalFlags::ICANON | LocalFlags::ISIG | LocalFlags::ECHO);
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open ssh trace tty state log");
        // One write per entry, so concurrent stub processes cannot interleave their lines.
        log.write_all(if sane { b"sane\n" } else { b"damaged\n" })
            .expect("write ssh trace tty state");
    }
    if !enter_raw {
        return;
    }
    if let Some(ms) = env_millis("RIMZ_TEST_SSH_RAW_DELAY_MS") {
        std::thread::sleep(ms);
    }
    let shell = settings.clone();
    termios::cfmakeraw(&mut settings);
    termios::tcsetattr(&stdin, SetArg::TCSANOW, &settings).expect("set ssh trace tty raw");
    let Some(ms) = env_millis("RIMZ_TEST_SSH_COOKED_AFTER_MS") else {
        return;
    };
    std::thread::sleep(ms);
    termios::tcsetattr(&stdin, SetArg::TCSANOW, &shell).expect("leave ssh trace tty raw");
    if let Some(path) = env::var_os("RIMZ_TEST_SSH_TTY_STATE_LOG") {
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open ssh trace tty state log");
        log.write_all(b"cooked\n")
            .expect("write ssh trace tty state");
    }
}

fn write_tty_if_requested() {
    use std::os::fd::AsFd as _;

    if let Ok(text) = env::var("RIMZ_TEST_SSH_TTY_WRITE") {
        nix::unistd::write(std::io::stdin().as_fd(), text.as_bytes())
            .expect("write ssh trace stdin terminal");
    }
}

fn env_millis(key: &str) -> Option<std::time::Duration> {
    let ms = env::var(key).ok()?.parse().ok()?;
    Some(std::time::Duration::from_millis(ms))
}

/// Records the attach's pid and the terminal its stdin names, so a test can
/// tell the relay's pty from its own terminal and wait for this attach's exit.
fn record_attach_identity_if_requested() {
    use std::os::fd::AsFd as _;

    if let Some(path) = env::var_os("RIMZ_TEST_SSH_PID_FILE") {
        // Published by rename: a test polls for the file and reads it once, and a file
        // written in place can be seen created and still empty.
        let mut staged = path.clone();
        staged.push(".partial");
        std::fs::write(&staged, std::process::id().to_string()).expect("write ssh trace pid");
        std::fs::rename(&staged, &path).expect("publish ssh trace pid");
    }
    let Some(path) = env::var_os("RIMZ_TEST_SSH_TTY_NAME_LOG") else {
        return;
    };
    let name = nix::unistd::ttyname(std::io::stdin().as_fd())
        .map_or_else(|_| "none".to_owned(), |name| name.display().to_string());
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open ssh trace tty name log");
    log.write_all(format!("{name}\n").as_bytes())
        .expect("write ssh trace tty name");
}

fn run_upload_receiver() -> ! {
    let (Some(rimz), Some(dir)) = (
        env::var_os("RIMZ_TEST_SSH_UPLOAD_RIMZ"),
        env::var_os("RIMZ_TEST_SSH_UPLOAD_DIR"),
    ) else {
        std::process::exit(127);
    };
    let mut receiver = std::process::Command::new(rimz);
    receiver.args(["remote", "upload", "--dir"]).arg(dir);
    if env::var_os("RIMZ_TEST_SSH_UPLOAD_STALL").is_none() {
        let status = receiver.status().expect("run upload receiver");
        std::process::exit(status.code().unwrap_or(1));
    }
    let mut child = receiver
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("spawn upload receiver");
    let mut stream = child.stdin.take().expect("receiver stdin");
    // One byte at a time, so no file byte after the header is consumed.
    let mut byte = [0_u8; 1];
    while std::io::stdin()
        .read(&mut byte)
        .expect("read upload header")
        == 1
    {
        stream.write_all(&byte).expect("forward upload header");
        if byte[0] == b'\n' {
            break;
        }
    }
    // The stream stays open, sending nothing, until the receiver gives up.
    let status = child.wait().expect("wait for upload receiver");
    drop(stream);
    std::process::exit(status.code().unwrap_or(1));
}

fn exit_web_prep() -> ! {
    if let Ok(stderr) = env::var("RIMZ_TEST_SSH_WEB_PREP_STDERR") {
        let mut stream = std::io::stderr().lock();
        stream
            .write_all(stderr.as_bytes())
            .expect("write prep stderr");
        stream.flush().expect("flush prep stderr");
    }
    let output = env::var("RIMZ_TEST_SSH_WEB_PREP_OUTPUT").unwrap_or_else(|_| {
        r#"{"version":"rimz.web.v2","url":"http://127.0.0.1:8200/?room=rimz-project-a1b2c3","session":"rimz-project-a1b2c3","port":8200,"credential":{"username":"rimz","secret":"test-web-token"}}"#.to_owned()
    });
    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(output.as_bytes())
        .expect("write prep stdout");
    stdout.flush().expect("flush prep stdout");
    if env::var_os("RIMZ_TEST_SSH_WEB_PREP_PLAN").is_some() {
        exit_from_plan("RIMZ_TEST_SSH_WEB_PREP_PLAN");
    }
    let code = env::var("RIMZ_TEST_SSH_WEB_PREP_STATUS")
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or(0);
    std::process::exit(code);
}

fn run_web_tunnel(argv: &[String]) -> ! {
    let mut listener = (env::var_os("RIMZ_TEST_SSH_TUNNEL_LISTEN").is_some()
        || env::var_os("RIMZ_TEST_SSH_TUNNEL_HTTP_LOG").is_some())
    .then(|| {
        let forwarding = argv
            .windows(2)
            .find(|args| args[0] == "-L")
            .map(|args| args[1].as_str())
            .expect("tunnel invocation has -L forwarding");
        let local_port = forwarding
            .split(':')
            .nth(1)
            .and_then(|port| port.parse::<u16>().ok())
            .expect("-L forwarding has a local port");
        std::net::TcpListener::bind(("127.0.0.1", local_port)).expect("bind tunnel listener")
    });
    if let Some(log) = env::var_os("RIMZ_TEST_SSH_TUNNEL_HTTP_LOG") {
        let listener = listener.take().expect("HTTP tunnel listener");
        std::thread::spawn(move || serve_web_tunnel(listener, std::path::Path::new(&log)));
    }
    let _listener = listener;
    if let Some(path) = env::var_os("RIMZ_TEST_SSH_TUNNEL_EXIT_GATE") {
        wait_for_gate(std::path::Path::new(&path));
    }
    exit_from_plan("RIMZ_TEST_SSH_TUNNEL_PLAN");
}

fn serve_web_tunnel(listener: std::net::TcpListener, log: &std::path::Path) {
    for connection in listener.incoming() {
        let Ok(mut stream) = connection else {
            return;
        };
        let Some(head) = read_http_head(&mut stream) else {
            continue;
        };
        let mut output = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .expect("open tunnel HTTP log");
        // Each entry and its separator go out in one write, so concurrent entries stay whole.
        output
            .write_all(&[head.as_slice(), b"\n---\n"].concat())
            .expect("log tunnel request");

        if head
            .windows(b"Upgrade: websocket".len())
            .any(|window| window.eq_ignore_ascii_case(b"Upgrade: websocket"))
        {
            stream
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\nserver-frame")
                .expect("write upgrade response");
            let mut frame = [0_u8; 12];
            stream.read_exact(&mut frame).expect("read client frame");
            output
                .write_all(&[frame.as_slice(), b"\n---\n"].concat())
                .expect("log client frame");
        } else {
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .expect("write HTTP response");
        }
    }
}

fn read_http_head(stream: &mut impl Read) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while head.len() < 64 * 1024 {
        match stream.read(&mut byte) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {
                head.push(byte[0]);
                if head.ends_with(b"\r\n\r\n") {
                    return Some(head);
                }
            }
        }
    }
    None
}

fn run_web_control_forward() -> ! {
    if let Some(path) = env::var_os("RIMZ_TEST_SSH_TUNNEL_READY_GATE") {
        wait_for_gate(std::path::Path::new(&path));
    }
    exit_from_plan("RIMZ_TEST_SSH_TUNNEL_PLAN");
}

fn run_control_master(argv: &[String]) -> ! {
    if let Ok(stderr) = env::var("RIMZ_TEST_SSH_MASTER_STDERR") {
        let mut stream = std::io::stderr().lock();
        stream
            .write_all(stderr.as_bytes())
            .expect("write master stderr");
        stream.flush().expect("flush master stderr");
    }
    let dial = env::var_os("RIMZ_TEST_SSH_MASTER_DIAL").is_some()
        && !env::var_os("RIMZ_TEST_SSH_MASTER_PLAN").is_some_and(|path| {
            match std::fs::read_to_string(path) {
                Ok(plan) => plan.lines().next().is_some(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => panic!("read master plan: {error}"),
            }
        });
    let code = if dial {
        let path = env::var_os("RIMZ_TEST_SSH_G_FILE").expect("RIMZ_TEST_SSH_G_FILE unset");
        let config = std::fs::read_to_string(path).expect("read ssh -G fixture");
        let fields = config
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                Some((words.next()?, words.next()?))
            })
            .collect::<std::collections::HashMap<_, _>>();
        let hostname = fields.get("hostname").expect("ssh -G hostname");
        let port = fields
            .get("port")
            .expect("ssh -G port")
            .parse::<u16>()
            .expect("ssh -G numeric port");
        if std::net::TcpStream::connect((*hostname, port)).is_err() {
            writeln!(
                std::io::stderr().lock(),
                "ssh: connect to host {hostname} port {port}: Connection refused"
            )
            .expect("write master connection failure");
            std::process::exit(255);
        }
        0
    } else {
        pop_exit_plan("RIMZ_TEST_SSH_MASTER_PLAN").unwrap_or(0)
    };
    if code != 0 {
        std::process::exit(code);
    }
    let publish_ready = pop_exit_plan("RIMZ_TEST_SSH_MASTER_READY_PLAN")
        .map(|value| value != 0)
        .unwrap_or(true);
    if publish_ready {
        publish_control_master_if_requested(argv);
    }
    if let Some(path) = env::var_os("RIMZ_TEST_SSH_MASTER_EXIT_GATE") {
        wait_for_gate(std::path::Path::new(&path));
        exit_from_plan("RIMZ_TEST_SSH_MASTER_EXIT_PLAN");
    }
    if let Ok(ms) = env::var("RIMZ_TEST_SSH_MASTER_EXIT_MS")
        && let Ok(ms) = ms.parse::<u64>()
    {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        exit_from_plan("RIMZ_TEST_SSH_MASTER_EXIT_PLAN");
    }
    loop {
        std::thread::park_timeout(std::time::Duration::from_secs(60));
    }
}

fn wait_for_gate(path: &std::path::Path) {
    while !path.exists() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn exit_from_plan(key: &str) -> ! {
    std::process::exit(pop_exit_plan(key).unwrap_or(0));
}

fn exit_attach_from_plan(argv: &[String]) -> ! {
    let line = pop_plan_line("RIMZ_TEST_SSH_PLAN").unwrap_or_default();
    let code = match line.as_str() {
        "escape" => std::process::exit(255),
        "" => 0,
        _ => line.parse().expect("plan line is an exit code or escape"),
    };
    if code == 255
        && let Some(path) = control_master_marker(argv)
    {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("remove control-master marker {}: {err}", path.display()),
        }
    }
    std::process::exit(code);
}

fn pop_exit_plan(key: &str) -> Option<i32> {
    pop_plan_line(key).map(|line| {
        if line.is_empty() {
            0
        } else {
            line.parse().expect("plan line is an exit code")
        }
    })
}

fn pop_plan_line(key: &str) -> Option<String> {
    let plan_path = env::var_os(key)?;
    let plan = std::fs::read_to_string(&plan_path).expect("read plan");
    let mut lines = plan.lines();
    let line = lines.next().unwrap_or_default().trim().to_owned();
    let rest = lines.collect::<Vec<_>>().join("\n");
    // Published by rename: a SIGKILL at a deadline cannot leave the plan
    // truncated and empty for the replacement attempt.
    let mut staged = plan_path.clone();
    staged.push(format!(".partial.{}", std::process::id()));
    std::fs::write(&staged, rest).expect("rewrite plan");
    std::fs::rename(&staged, &plan_path).expect("publish plan");
    Some(line)
}

fn record_stdin_if_requested() -> bool {
    match pop_plan_line("RIMZ_TEST_SSH_STDIN_PLAN").as_deref() {
        None | Some("ignore") => false,
        Some("record") => {
            record_stdin_until_sentinel();
            true
        }
        Some(mode) => panic!("unknown stdin plan mode: {mode}"),
    }
}

fn record_stdin_until_sentinel() {
    use std::os::fd::AsFd as _;

    use nix::poll::{PollFd, PollFlags, poll};

    let log_path = env::var_os("RIMZ_TEST_SSH_STDIN_LOG")
        .expect("RIMZ_TEST_SSH_STDIN_LOG unset for record mode");
    let sentinel = env::var("RIMZ_TEST_SSH_STDIN_UNTIL")
        .expect("RIMZ_TEST_SSH_STDIN_UNTIL unset for record mode")
        .into_bytes();
    assert!(!sentinel.is_empty(), "stdin sentinel must not be empty");

    let stdin = std::io::stdin();
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .expect("open ssh trace stdin log");
    let mut recorded = Vec::new();
    let mut buffer = [0u8; 256];
    let mut size_log = env::var_os("RIMZ_TEST_SSH_SIZE_LOG").map(|path| (path, None));
    let winched = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let winch_log = env::var_os("RIMZ_TEST_SSH_WINCH_LOG").inspect(|_| {
        signal_hook::flag::register(signal_hook::consts::SIGWINCH, winched.clone())
            .expect("register ssh trace SIGWINCH");
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        if let Some((path, last)) = &mut size_log {
            record_size_change(&stdin, path, last);
        }
        if let Some(path) = &winch_log
            && winched.swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            record_size_change(&stdin, path, &mut None);
        }
        let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, 50u16) {
            Ok(0) | Err(nix::errno::Errno::EINTR) => continue,
            Ok(_) => {}
            Err(err) => panic!("poll ssh trace stdin: {err}"),
        }
        let count = stdin
            .lock()
            .read(&mut buffer)
            .expect("read ssh trace stdin");
        assert_ne!(count, 0, "ssh trace stdin closed before sentinel");
        log.write_all(&buffer[..count])
            .expect("write ssh trace stdin log");
        log.flush().expect("flush ssh trace stdin log");
        recorded.extend_from_slice(&buffer[..count]);
        if recorded
            .windows(sentinel.len())
            .any(|window| window == sentinel)
        {
            return;
        }
    }
    panic!("ssh trace stdin sentinel was not received before deadline");
}

/// Appends `<rows> <cols>` whenever the size stdin reports changes.
fn record_size_change(
    stdin: &std::io::Stdin,
    path: &std::ffi::OsStr,
    last: &mut Option<(u16, u16)>,
) {
    let Ok(size) = rustix::termios::tcgetwinsize(stdin) else {
        return;
    };
    let size = (size.ws_row, size.ws_col);
    if *last == Some(size) {
        return;
    }
    *last = Some(size);
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open ssh trace size log");
    log.write_all(format!("{} {}\n", size.0, size.1).as_bytes())
        .expect("write ssh trace size");
}

fn is_config_query(argv: &[String]) -> bool {
    argv.iter().any(|arg| arg == "-G")
}

fn exit_config_query() -> ! {
    let Some(path) = env::var_os("RIMZ_TEST_SSH_G_FILE") else {
        std::process::exit(255);
    };
    let output = std::fs::read(path).expect("read ssh -G fixture");
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&output).expect("write ssh -G fixture");
    stdout.flush().expect("flush ssh -G fixture");
    std::process::exit(0);
}

fn is_control_check(argv: &[String]) -> bool {
    argv.windows(2)
        .any(|args| args[0] == "-O" && args[1] == "check")
}

fn is_forward_control(argv: &[String]) -> bool {
    argv.windows(2)
        .any(|args| args[0] == "-O" && matches!(args[1].as_str(), "forward" | "cancel"))
}

fn is_path_preflight(argv: &[String]) -> bool {
    argv.iter().any(|arg| arg.starts_with("test -d "))
}

fn exit_control_check(argv: &[String]) -> ! {
    if let Some(delay) = env_millis("RIMZ_TEST_CONTROL_CHECK_DELAY_MS") {
        std::thread::sleep(delay);
    }
    let ready = control_master_marker(argv)
        .map(|path| path.exists())
        .unwrap_or(true);
    std::process::exit(if ready { 0 } else { 255 });
}

fn record_probe_before_master_if_needed() {
    let Some(ready_path) = env::var_os("RIMZ_TEST_CONTROL_MASTER_READY") else {
        return;
    };
    if std::path::PathBuf::from(ready_path).exists() {
        return;
    }
    if let Some(path) = env::var_os("RIMZ_TEST_PROBE_BEFORE_MASTER") {
        std::fs::write(path, b"probe ran before ControlMaster was ready")
            .expect("record fallback probe");
    }
}

fn publish_control_master_if_requested(argv: &[String]) {
    let Some(path) = control_master_marker(argv) else {
        return;
    };
    if let Ok(ms) = env::var("RIMZ_TEST_CONTROL_MASTER_READY_DELAY_MS")
        && let Ok(ms) = ms.parse::<u64>()
    {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    std::fs::write(path, b"ready").expect("publish control-master marker");
}

/// Use an explicit test marker when one is configured. Otherwise mirror
/// OpenSSH's socket lifecycle at the `ControlPath` itself: successful shim
/// masters publish it, `ssh -O check` observes it, and the supervisor removes
/// it when the owning master guard ends. This keeps a fast failed master from
/// looking established merely because the check process won a scheduler race.
fn control_master_marker(argv: &[String]) -> Option<std::path::PathBuf> {
    if let Some(path) = env::var_os("RIMZ_TEST_CONTROL_MASTER_READY") {
        return Some(path.into());
    }
    argv.windows(2)
        .find(|args| args[0] == "-S")
        .map(|args| std::path::PathBuf::from(&args[1]))
        .or_else(|| {
            argv.iter()
                .find_map(|arg| arg.strip_prefix("ControlPath="))
                .map(std::path::PathBuf::from)
        })
}

fn wait_for_probe_if_requested(log_path: &std::ffi::OsStr) {
    let Some(timeout) = env::var("RIMZ_TEST_WAIT_FOR_PROBE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map(std::time::Duration::from_millis)
    else {
        return;
    };
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if std::fs::read_to_string(log_path)
            .is_ok_and(|log| log.contains("remote link-stats ingest"))
        {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn claim_probe_silence() -> bool {
    let Some(path) = env::var_os("RIMZ_TEST_PROBE_SILENT_ONCE_FILE") else {
        return true;
    };
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => panic!("claim probe silence: {error}"),
    }
}

fn ack_probe_stream() {
    use std::os::fd::AsFd as _;

    use nix::poll::{PollFd, PollFlags, poll};

    let stdin = std::io::stdin();
    let mut stdin = std::io::BufReader::new(std::fs::File::from(
        nix::unistd::dup(&stdin).expect("duplicate probe stdin"),
    ));
    let mut stdout = std::io::stdout().lock();
    // Count only caught-up probes before going silent: the newest seq is still in the
    // supervisor's 30-probe window, even after a read backlog.
    let silent_after_acks = env::var("RIMZ_TEST_PROBE_SILENT_AFTER_ACKS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|_| claim_probe_silence());
    let mut ack_count = 0u64;
    let reported_port = env::var("RIMZ_TEST_PROBE_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok());
    let room_scoped = env::var("RIMZ_TEST_PROBE_PORTS_SCOPE").as_deref() == Ok("room");
    // Open lines go out once, after the first probe that says the laptop opens URLs.
    let mut open_urls = env::var("RIMZ_TEST_PROBE_OPEN_URLS").unwrap_or_default();
    loop {
        let mut line = String::new();
        match stdin.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let Some(seq) = value.get("seq").and_then(|seq| seq.as_u64()) else {
            continue;
        };
        if let Some(limit) = silent_after_acks {
            if ack_count >= limit || !stdin.buffer().is_empty() {
                continue;
            }
            let mut fds = [PollFd::new(stdin.get_ref().as_fd(), PollFlags::POLLIN)];
            poll(&mut fds, 0u16).expect("poll probe stdin");
            if fds[0]
                .revents()
                .is_some_and(|events| events.contains(PollFlags::POLLIN))
            {
                continue;
            }
        }
        match reported_port {
            Some(port) if room_scoped => {
                writeln!(
                    stdout,
                    r#"{{"v":"rimz.link.v1","seq":{seq},"ports":[{port}],"ports_scope":"room"}}"#
                )
                .expect("write ack");
            }
            Some(port) if ack_count > 0 => {
                writeln!(
                    stdout,
                    r#"{{"v":"rimz.link.v1","seq":{seq},"ports":[{port}]}}"#
                )
                .expect("write ack");
            }
            Some(_) => {
                writeln!(stdout, r#"{{"v":"rimz.link.v1","seq":{seq},"ports":[]}}"#)
                    .expect("write ack");
            }
            None => {
                writeln!(stdout, r#"{{"v":"rimz.link.v1","seq":{seq}}}"#).expect("write ack");
            }
        }
        if value.get("opens_urls").and_then(|opens| opens.as_bool()) == Some(true) {
            for url in std::mem::take(&mut open_urls).split_whitespace() {
                writeln!(
                    stdout,
                    "{}",
                    serde_json::json!({"v": "rimz.link.v1", "open": url})
                )
                .expect("write open line");
            }
        }
        stdout.flush().expect("flush ack");
        ack_count = ack_count.saturating_add(1);
    }
}
