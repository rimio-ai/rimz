use super::*;
use crate::child_process::{TEMP_ROOT_KEYS_ENV, USER_TMPDIR_ENV};

#[test]
fn mux_context_removal_preserves_explicit_env_and_endpoints() {
    let spec = CommandSpec::new("zellij")
        .env_remove("ALREADY_REMOVED")
        .env("ZELLIJ_PANE_ID", "terminal_7")
        .without_mux_context()
        .env("TMUX_PANE", "%8");
    let names = [
        "TMUX",
        "TMUX_PANE",
        "ZELLIJ",
        "ZELLIJ_PANE_ID",
        "ZELLIJ_SESSION_NAME",
        "ZELLIJ_SESSION_ID",
    ];
    assert_eq!(crate::mux::AMBIENT_MUX_ENV.as_slice(), names.as_slice());
    for key in names {
        assert!(spec.env_remove.contains(key), "{key} remains inherited");
    }
    assert_eq!(spec.env_remove.len(), names.len() + 1);
    assert!(spec.env_remove.contains("ALREADY_REMOVED"));
    for key in ["TMUX_TMPDIR", "ZELLIJ_SOCKET_DIR"] {
        assert!(!spec.env_remove.contains(key));
    }
    for (key, value) in [("ZELLIJ_PANE_ID", "terminal_7"), ("TMUX_PANE", "%8")] {
        assert_eq!(spec.env.get(key).map(String::as_str), Some(value));
        assert_eq!(
            spec.to_command()
                .get_envs()
                .find(|(name, _)| *name == key)
                .and_then(|(_, value)| value),
            Some(std::ffi::OsStr::new(value)),
        );
    }
}

#[test]
fn a_saved_user_tmpdir_replaces_the_inherited_one() {
    let outside = CommandSpec::new("zellij").restore_user_tmpdir(None, Some("CLAUDE_CODE_TMPDIR"));
    assert!(outside.env.is_empty() && outside.env_remove.is_empty());

    let saved = CommandSpec::new("zellij").restore_user_tmpdir(
        Some("/var/folders/t"),
        Some("CLAUDE_CODE_TMPDIR OTHER_TMPDIR"),
    );
    assert_eq!(
        saved.env.get("TMPDIR").map(String::as_str),
        Some("/var/folders/t")
    );
    assert!(saved.env_remove.contains(USER_TMPDIR_ENV));
    assert!(!saved.env.contains_key(USER_TMPDIR_ENV));
    for key in ["CLAUDE_CODE_TMPDIR", "OTHER_TMPDIR", TEMP_ROOT_KEYS_ENV] {
        assert!(saved.env_remove.contains(key), "{key}");
    }

    let none = CommandSpec::new("zellij").restore_user_tmpdir(Some(""), None);
    assert!(none.env.is_empty());
    assert!(none.env_remove.contains("TMPDIR") && none.env_remove.contains(USER_TMPDIR_ENV));

    let pinned = CommandSpec::new("zellij")
        .restore_user_tmpdir(Some(""), None)
        .env("TMPDIR", "/run/test");
    let command = pinned.to_command();
    assert_eq!(
        command
            .get_envs()
            .find(|(key, _)| *key == "TMPDIR")
            .and_then(|(_, value)| value),
        Some(std::ffi::OsStr::new("/run/test")),
        "an explicit spec TMPDIR still wins"
    );
}

#[cfg(unix)]
#[test]
fn only_tracked_commands_record_mux_wait_ms() {
    let lane = crate::lane::WorkLane::Other;
    crate::lane::set(lane);

    let before_untracked = crate::lane::mux_wait_ms(lane);
    CommandSpec::new("/bin/sh")
        .args(["-c", "sleep 0.05"])
        .output_raw_with_timeout(Duration::from_secs(2))
        .expect("untracked command runs");
    assert_eq!(
        crate::lane::mux_wait_ms(lane),
        before_untracked,
        "untracked CommandSpec must not record mux_wait_ms"
    );

    let before_tracked = crate::lane::mux_wait_ms(lane);
    CommandSpec::new("/bin/sh")
        .args(["-c", "sleep 0.05"])
        .track_mux_wait()
        .output_raw_with_timeout(Duration::from_secs(2))
        .expect("tracked command runs");
    assert!(
        crate::lane::mux_wait_ms(lane) > before_tracked,
        "tracked CommandSpec must record mux_wait_ms"
    );
}

#[test]
fn error_text_handles_out_of_bounds_and_empty_redacted_arg() {
    let out_of_bounds = CommandSpec::new("tmux")
        .arg("list-sessions")
        .redact_arg_in_errors(5, "server");
    assert_eq!(out_of_bounds.error_text("failed".to_owned()), "failed");
    assert!(matches!(
        out_of_bounds.command_error("failed".to_owned()),
        MuxErr::Command { ref args, ref stderr, .. }
            if args == "list-sessions" && stderr == "failed"
    ));

    let empty_arg = CommandSpec::new("tmux")
        .args(["-S", "", "list-sessions"])
        .redact_arg_in_errors(1, "server");
    assert_eq!(empty_arg.error_text("failed".to_owned()), "failed");
    assert!(matches!(
        empty_arg.command_error("failed".to_owned()),
        MuxErr::Command { ref args, ref stderr, .. }
            if args == "-S  list-sessions" && stderr == "failed"
    ));
}

#[cfg(unix)]
#[test]
fn run_with_timeout_redacts_args_and_stderr_in_debug_logs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log_path = dir.path().join("debug.log");
    let secret = "/tmp/secret-rimz-socket";
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(std::sync::Mutex::new(
            std::fs::File::create(&log_path).expect("log file"),
        ))
        .finish();

    let err = tracing::subscriber::with_default(subscriber, || {
        CommandSpec::new("/bin/sh")
            .args([
                "-c",
                "printf '%s: boom\\n' \"$1\" >&2; exit 1",
                "sh",
                secret,
            ])
            .redact_arg_in_errors(3, "server")
            .run_with_timeout(Duration::from_secs(2))
            .unwrap_err()
    });
    assert!(
        matches!(
            &err,
            MuxErr::Command { args, stderr, .. }
                if !args.contains(secret)
                    && args.contains("server")
                    && !stderr.contains(secret)
                    && stderr.contains("server: boom")
        ),
        "command error should redact both args and stderr: {err:?}"
    );

    let log = std::fs::read_to_string(&log_path).expect("read log");
    assert!(
        log.contains("mux command exited unsuccessfully"),
        "expected debug log entry: {log}"
    );
    assert!(
        !log.contains(secret),
        "debug log leaked redacted arg or stderr: {log}"
    );
    assert!(
        log.contains("server"),
        "debug log should carry replacement token: {log}"
    );

    let overlapping = CommandSpec::new("/bin/sh")
        .args([
            "-c",
            "printf '%s: boom\\n' \"$1\" >&2; exit 1",
            "sh",
            "serv",
        ])
        .redact_arg_in_errors(3, "server")
        .run_with_timeout(Duration::from_secs(2))
        .unwrap_err();
    assert!(
        matches!(
            &overlapping,
            MuxErr::Command { stderr, .. }
                if stderr.trim() == "server: boom"
        ),
        "redaction must not apply twice when replacement contains the redacted token: {overlapping:?}"
    );
}
