//! Palette guards and printed room commands without a live multiplexer.

use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::common::Env;
use crate::common::ssh_trace::{Answers, FakeTerminal};

#[track_caller]
fn palette_footer(env: &Env, query: &str) -> String {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 120,
            ..Default::default()
        })
        .unwrap();
    let session = env.resolve_workspace(&env.project_root).session_name;
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.home_root);
    command.args([
        "palette",
        "--mode",
        "commands",
        "--session-name",
        &session,
        "--mux",
        "tmux",
    ]);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let terminal = FakeTerminal::new(pair.master, Duration::ZERO, Answers::StatusOnly);
    let mut footer = String::new();
    for input in ["", query] {
        terminal.write(input.as_bytes());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let output = terminal.output();
            assert!(
                !output.windows(4).any(|bytes| bytes == b"\x1b[6n"),
                "palette emitted ESC[6n] cursor-position query"
            );
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(24).unwrap(),
                NonZeroU16::new(120).unwrap(),
                0,
            );
            parser.process(&output);
            let screen = parser.screen().contents();
            let input_prefix = format!(" > {input}█");
            let input_row = screen.lines().nth(1).unwrap_or_default();
            footer = screen
                .lines()
                .next_back()
                .unwrap_or_default()
                .trim_start()
                .split("  ")
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_owned();
            let prefix = if input.is_empty() {
                "$ rimz agents list".to_owned()
            } else {
                format!("$ rimz {input} --session-name")
            };
            if input_row.starts_with(&input_prefix)
                && (footer == "nothing to run" || footer.starts_with(&prefix))
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "palette did not settle for {input:?}, footer {footer:?}: {screen}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // Commands mode opens in typing; first Esc enters navigating (`j/k` badge), second Esc closes.
    // Wait for navigating to draw so crossterm does not coalesce back-to-back ESC bytes into
    // Alt-Esc.
    terminal.write(b"\x1b");
    let nav_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut parser = vt100::Parser::new(
            NonZeroU16::new(24).unwrap(),
            NonZeroU16::new(120).unwrap(),
            0,
        );
        parser.process(&terminal.output());
        let screen = parser.screen().contents();
        if screen
            .lines()
            .nth(1)
            .is_some_and(|line| line.contains("j/k"))
        {
            break;
        }
        assert!(
            Instant::now() < nav_deadline,
            "palette did not enter navigating after first Esc: {screen}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    terminal.write(b"\x1b");
    assert!(child.wait().unwrap().success());
    terminal.finish();
    footer
}

#[test]
fn printed_sidebar_navigation_resolves_the_palettes_named_room_off_room() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;
    let mut actual = Vec::new();
    for verb in ["walk next", "walk prev", "slot 9", "last"] {
        let footer = palette_footer(&env, &format!("sidebar {verb}"));
        actual.push(footer);
    }
    assert_eq!(
        actual,
        ["walk next", "walk prev", "slot 9", "last"]
            .map(|verb| format!("$ rimz sidebar {verb} --session-name {session}"))
    );
    for footer in actual {
        let args = shlex::split(footer.trim_start_matches("$ ")).unwrap();
        let output = env
            .rimz()
            .current_dir(&env.home_root)
            .args(["--mux", "tmux"])
            .args(&args[1..])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("rimz sidebar repair"), "{footer}: {stderr}");
        assert!(!stderr.contains("no room"), "{footer}: {stderr}");
    }
}

#[cfg(target_os = "linux")]
struct PopupFixture {
    env: Env,
    bin: std::path::PathBuf,
    trace: std::path::PathBuf,
    during: std::path::PathBuf,
}

#[cfg(target_os = "linux")]
impl PopupFixture {
    fn new() -> Self {
        let env = Env::new();
        env.record(&env.project_root);
        let bin = env.project_root.join("bin");
        crate::common::write_path_shim(
            &bin,
            "tmux",
            r#"if [ "$1" = -S ]; then shift 3; fi
printf '%s\n' "$1" >> "$RIMZ_TEST_POPUP_TRACE"
case "$1" in
  -V) printf 'tmux 3.8\n' ;;
  list-clients)
    if [ "$RIMZ_TEST_POPUP_VIEW_FAIL" = 1 ]; then exit 1; fi
    case "$*" in
      *client_width*) printf '%s\n' "${RIMZ_TEST_POPUP_AREA:-}" ;;
      *) printf 'human|%%7|1|root||attached,focused\n' ;;
    esac ;;
  display-popup)
    printf '%s\n' "$@" > "$RIMZ_TEST_POPUP_TRACE.argv"
    if [ -f "$RIMZ_TEST_POPUP_TYPING" ]; then
      cp "$RIMZ_TEST_POPUP_TYPING" "$RIMZ_TEST_POPUP_DURING"
    fi
    sleep 0.025
    if [ "$RIMZ_TEST_POPUP_FAIL" = 1 ]; then printf 'popup refused\n' >&2; fi
    exit "${RIMZ_TEST_POPUP_FAIL:-0}" ;;
esac"#,
        );
        Self {
            trace: env.project_root.join("popup.trace"),
            during: env.project_root.join("popup.during.json"),
            env,
            bin,
        }
    }

    fn command(&self) -> std::process::Command {
        let mut command = self.env.rimz();
        command
            .args(["palette", "--popup", "--client", "human", "--mux", "tmux"])
            .env(
                "PATH",
                format!("{}:{}", self.bin.display(), std::env::var("PATH").unwrap()),
            )
            .env("RIMZ_TEST_POPUP_TRACE", &self.trace)
            .env("RIMZ_TEST_POPUP_DURING", &self.during)
            .env("RIMZ_TEST_POPUP_TYPING", self.typing_path());
        command
    }

    fn typing_path(&self) -> std::path::PathBuf {
        self.env.runtime_paths().lane_path("typing.json")
    }

    fn quiet(path: &std::path::Path) -> Option<u64> {
        let bytes = std::fs::read(path).ok()?;
        let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        record["panes"]["tmux:%7"]["quiet_until_ms"].as_u64()
    }
}

#[cfg(target_os = "linux")]
#[test]
fn popup_stamps_its_clients_pane_before_and_after_each_backend_result() {
    let mut actual = Vec::new();
    for fail in [false, true] {
        let fixture = PopupFixture::new();
        let output = fixture
            .command()
            .env("RIMZ_TEST_POPUP_FAIL", if fail { "1" } else { "0" })
            .output()
            .unwrap();
        let during = PopupFixture::quiet(&fixture.during);
        let after = PopupFixture::quiet(&fixture.typing_path());
        actual.push((
            fail,
            output.status.success(),
            during.is_some(),
            after
                .zip(during)
                .is_some_and(|(after, during)| after > during),
        ));
    }
    assert_eq!(
        actual,
        [(false, true, true, true), (true, false, true, true)]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn popup_still_opens_when_its_typing_stamp_or_client_view_fails() {
    let mut actual = Vec::new();
    for failure in ["stamp", "view"] {
        let fixture = PopupFixture::new();
        let lock = fixture.env.runtime_paths().locks_dir.join("typing.lock");
        let _guard =
            (failure == "stamp").then(|| rimz::disk::lock::WorkspaceLock::acquire(&lock).unwrap());
        let output = fixture
            .command()
            .env(
                "RIMZ_TEST_POPUP_VIEW_FAIL",
                if failure == "view" { "1" } else { "0" },
            )
            .output()
            .unwrap();
        let trace = std::fs::read_to_string(&fixture.trace).unwrap();
        actual.push((
            failure,
            output.status.success(),
            trace.lines().any(|line| line == "list-clients"),
            trace.lines().any(|line| line == "display-popup"),
            fixture.typing_path().exists(),
        ));
    }
    assert_eq!(
        actual,
        [
            ("stamp", true, true, true, false),
            ("view", true, true, true, false)
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn popup_sizes_from_the_theme_file_read_at_each_open() {
    let fixture = PopupFixture::new();
    let theme = fixture.env.rimz_home().join("theme.toml");
    let mut sizes = Vec::new();
    for body in [
        "[theme.display.popup]\nwidth_percent = 50\nmax_rows = 30\n",
        "[theme.display.popup]\nmax_cols = 120\nheight_percent = 100\n",
    ] {
        std::fs::write(&theme, body).unwrap();
        let output = fixture
            .command()
            .env("RIMZ_TEST_POPUP_AREA", "human 255 77 255 77")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let argv = std::fs::read_to_string(fixture.trace.with_extension("trace.argv")).unwrap();
        let words = argv.lines().collect::<Vec<_>>();
        let word_after = |flag: &str| {
            let at = words.iter().position(|word| *word == flag).unwrap();
            words[at + 1].to_owned()
        };
        sizes.push((word_after("-w"), word_after("-h")));
    }
    assert_eq!(
        sizes,
        [
            ("127".to_owned(), "30".to_owned()),
            ("120".to_owned(), "40".to_owned())
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn popup_repeat_refuses_before_opening_without_a_readable_record() {
    for record in [None, Some("{\"args\": [")] {
        let fixture = PopupFixture::new();
        let path = fixture.env.runtime_paths().palette_last_launch_path();
        if let Some(body) = record {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
        }
        let output = fixture.command().arg("--repeat").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{record:?}: {stderr}");
        assert!(
            stderr.contains(
                "no palette launch to repeat in this room; start one with rimz palette --mode new"
            ),
            "{record:?}: {stderr}"
        );
        let trace = std::fs::read_to_string(&fixture.trace).unwrap_or_default();
        assert!(
            !trace.lines().any(|line| line == "display-popup"),
            "{record:?}: {trace}"
        );
    }
}

#[test]
fn palette_without_a_terminal_names_the_popup_escape() {
    let env = Env::new();
    let output = env.rimz().arg("palette").output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("rimz palette needs a terminal; run `rimz palette --popup`"),
        "{stderr}"
    );
}

#[test]
fn palette_resolves_the_named_room_before_opening_a_popup() {
    let env = Env::new();
    let output = env
        .rimz()
        .args([
            "palette",
            "--popup",
            "--session-name",
            "missing-room",
            "--mux",
            "tmux",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "no room for session missing-room: run `rimz start` there, or pass --root <room>"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("multiplexer command"), "{stderr}");
}

#[test]
fn palette_draws_without_cursor_position_query() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;
    for (mode, expected_footer) in [
        ("cards", "esc close"),
        ("commands", "$ rimz agents list"),
        ("new", "esc close"),
    ] {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 120,
                ..Default::default()
            })
            .unwrap();
        let mut command = CommandBuilder::new(env.rimz_bin());
        env.pin_pty_command(&mut command);
        command.cwd(&env.home_root);
        command.args([
            "palette",
            "--mode",
            mode,
            "--session-name",
            &session,
            "--mux",
            "tmux",
        ]);
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let mut writer = pair.master.take_writer().unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let reader_buf = Arc::clone(&captured);
        let reader_thread = std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(count) = reader.read(&mut chunk) {
                if count == 0 {
                    break;
                }
                reader_buf
                    .lock()
                    .unwrap()
                    .extend_from_slice(&chunk[..count]);
            }
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let output = captured.lock().unwrap().clone();
            assert!(
                !output.windows(4).any(|bytes| bytes == b"\x1b[6n"),
                "mode {mode}: palette emitted ESC[6n] cursor-position query"
            );
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(24).unwrap(),
                NonZeroU16::new(120).unwrap(),
                0,
            );
            parser.process(&output);
            let screen = parser.screen().contents();
            let footer = screen.lines().next_back().unwrap_or_default();
            if footer.contains(expected_footer) {
                break;
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!(
                    "mode {mode}: palette exited ({status:?}) before drawing frame; output: {output:?}, screen:\n{screen}"
                );
            }
            assert!(
                Instant::now() < deadline,
                "mode {mode}: timed out waiting for first frame without query replies:\n{screen}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        writer.write_all(b"\x03").unwrap();
        writer.flush().unwrap();
        assert!(
            child.wait().unwrap().success(),
            "mode {mode}: palette did not exit cleanly on Ctrl-c"
        );
        drop(writer);
        drop(pair.master);
        let _ = reader_thread.join();
        let output = captured.lock().unwrap();
        assert!(
            !output.windows(4).any(|bytes| bytes == b"\x1b[6n"),
            "mode {mode}: palette emitted ESC[6n] cursor-position query"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn non_new_modes_and_popup_skip_definition_loads_and_unneeded_tput_probes() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;
    let rimz_home = env.rimz_home();
    std::fs::create_dir_all(rimz_home.join("agents")).unwrap();
    std::fs::write(rimz_home.join("config.toml"), "[mux]\ndefault = \"tmux\"\n").unwrap();
    std::fs::write(
        rimz_home.join("theme.toml"),
        "[theme]\nmode = \"truecolor\"\n",
    )
    .unwrap();
    std::fs::write(
        rimz_home.join("agents/sample.md"),
        "---\ndescription: Sample agent\nharness: claude\n---\nPrompt.\n",
    )
    .unwrap();

    // Publish a real pane frame so `refresh` exercises `PublishedSnapshotReader` + `enrich_core`.
    let frame = rimz::sidebar::frame::assemble_frame(
        Vec::new(),
        rimz::utils::time::unix_now_ms(),
        &session,
    );
    let frame_path = env.runtime_paths().pane_frame_path();
    std::fs::create_dir_all(frame_path.parent().unwrap()).unwrap();
    std::fs::write(&frame_path, serde_json::to_vec(&frame).unwrap()).unwrap();

    let bin = env.project_root.join("probe-bin");
    let tput_trace = env.home_root.join("tput-calls");
    crate::common::write_path_shim(
        &bin,
        "tput",
        "printf 'tput\\n' >> \"$RIMZ_TEST_TPUT_TRACE\"\nexit 1",
    );
    let loads = env.home_root.join("machine-config-loads");
    let path_with_shim = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());

    let cases: [(&str, &std::path::Path, Vec<&str>, &str); 4] = [
        (
            "cards-pinned",
            &env.home_root,
            vec![
                "palette",
                "--mode",
                "cards",
                "--session-name",
                &session,
                "--mux",
                "tmux",
            ],
            "esc close",
        ),
        (
            "commands-pinned",
            &env.home_root,
            vec![
                "palette",
                "--mode",
                "commands",
                "--session-name",
                &session,
                "--mux",
                "tmux",
            ],
            "$ rimz agents list",
        ),
        (
            "worktrees-pinned",
            &env.home_root,
            vec![
                "palette",
                "--mode",
                "worktrees",
                "--session-name",
                &session,
                "--mux",
                "tmux",
            ],
            "esc close",
        ),
        (
            "cards-autodetect-mux",
            &env.project_root,
            vec!["palette", "--mode", "cards"],
            "esc close",
        ),
    ];

    for (label, cwd, args, expected_footer) in cases {
        std::fs::write(&loads, "").unwrap();
        std::fs::write(&tput_trace, "").unwrap();
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 120,
                ..Default::default()
            })
            .unwrap();
        let mut command = CommandBuilder::new(env.rimz_bin());
        env.pin_pty_command(&mut command);
        command.cwd(cwd);
        command.env("PATH", &path_with_shim);
        command.env("TERM", "xterm-256color");
        command.env_remove("COLORTERM");
        command.env("RIMZ_TEST_MACHINE_CONFIG_LOAD_LOG", &loads);
        command.env("RIMZ_TEST_TPUT_TRACE", &tput_trace);
        command.args(args);
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let mut writer = pair.master.take_writer().unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let reader_buf = Arc::clone(&captured);
        let reader_thread = std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(count) = reader.read(&mut chunk) {
                if count == 0 {
                    break;
                }
                reader_buf
                    .lock()
                    .unwrap()
                    .extend_from_slice(&chunk[..count]);
            }
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let output = captured.lock().unwrap().clone();
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(24).unwrap(),
                NonZeroU16::new(120).unwrap(),
                0,
            );
            parser.process(&output);
            let screen = parser.screen().contents();
            if screen
                .lines()
                .next_back()
                .is_some_and(|line| line.contains(expected_footer))
            {
                break;
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("{label}: exited ({status:?}) before drawing frame:\n{screen}");
            }
            assert!(Instant::now() < deadline, "{label}: timed out:\n{screen}");
            std::thread::sleep(Duration::from_millis(10));
        }
        writer.write_all(b"\x03").unwrap();
        writer.flush().unwrap();
        assert!(child.wait().unwrap().success(), "{label}: non-zero exit");
        drop(writer);
        drop(pair.master);
        let _ = reader_thread.join();

        assert_eq!(
            std::fs::read_to_string(&loads).unwrap(),
            "",
            "{label}: unexpected full machine-config load"
        );
        assert_eq!(
            std::fs::read_to_string(&tput_trace).unwrap(),
            "",
            "{label}: unexpected tput probe when theme.mode is explicit truecolor"
        );
    }

    // Also prove the outer `--popup` launcher skips full definition loads.
    let fixture = PopupFixture::new();
    std::fs::write(&loads, "").unwrap();
    let output = fixture
        .command()
        .env("RIMZ_TEST_MACHINE_CONFIG_LOAD_LOG", &loads)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "popup failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&loads).unwrap(),
        "",
        "popup: unexpected full machine-config load"
    );
}
