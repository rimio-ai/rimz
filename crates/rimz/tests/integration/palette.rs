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
                "palette emitted ESC[6n cursor-position query"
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
                "$ rimz config set theme.scheme ‹scheme›".to_owned()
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
fn popup_repeat_opens_and_forwards_repeat_without_a_readable_record() {
    for record in [None, Some("{\"args\": [")] {
        let fixture = PopupFixture::new();
        let path = fixture.env.runtime_paths().palette_last_launch_path();
        if let Some(body) = record {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
        }
        let output = fixture.command().arg("--repeat").output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{record:?}: {stderr}");
        let trace = std::fs::read_to_string(&fixture.trace).unwrap_or_default();
        assert!(
            trace.lines().any(|line| line == "display-popup"),
            "{record:?}: {trace}"
        );
        let argv = std::fs::read_to_string(fixture.trace.with_extension("trace.argv")).unwrap();
        let words: Vec<&str> = argv.lines().collect();
        assert!(
            words.contains(&"--repeat"),
            "{record:?}: missing --repeat in popup argv: {words:?}"
        );
        assert!(
            !words.contains(&"--mode"),
            "{record:?}: --repeat should not also pass --mode: {words:?}"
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

#[track_caller]
fn run_palette_pty_until(
    label: &str,
    command: CommandBuilder,
    ready: impl Fn(&str) -> bool,
    on_output: impl Fn(&[u8]),
) -> Vec<u8> {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 120,
            ..Default::default()
        })
        .unwrap();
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
        on_output(&output);
        let mut parser = vt100::Parser::new(
            NonZeroU16::new(24).unwrap(),
            NonZeroU16::new(120).unwrap(),
            0,
        );
        parser.process(&output);
        let screen = parser.screen().contents();
        if ready(&screen) {
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!(
                "{label}: palette exited ({status:?}) before drawing frame; output: {output:?}, screen:\n{screen}"
            );
        }
        assert!(
            Instant::now() < deadline,
            "{label}: timed out waiting for frame:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    writer.write_all(b"\x03").unwrap();
    writer.flush().unwrap();
    assert!(
        child.wait().unwrap().success(),
        "{label}: palette did not exit cleanly on Ctrl-c"
    );
    drop(writer);
    drop(pair.master);
    let _ = reader_thread.join();
    Arc::try_unwrap(captured).unwrap().into_inner().unwrap()
}

#[track_caller]
fn run_palette_pty_until_footer(
    label: &str,
    command: CommandBuilder,
    expected_footer: &str,
    on_output: impl Fn(&[u8]),
) -> Vec<u8> {
    run_palette_pty_until(
        label,
        command,
        |screen| {
            screen
                .lines()
                .next_back()
                .is_some_and(|line| line.contains(expected_footer))
        },
        on_output,
    )
}

#[test]
fn palette_draws_without_cursor_position_query() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;
    for (mode, expected_footer) in [
        ("cards", "esc close"),
        ("commands", "$ rimz config set theme.scheme ‹scheme›"),
        ("keys", "$ rimz sidebar focus --toggle"),
        ("new", "esc close"),
    ] {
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
        let assert_no_cpr = |output: &[u8]| {
            assert!(
                !output.windows(4).any(|bytes| bytes == b"\x1b[6n"),
                "mode {mode}: palette emitted ESC[6n cursor-position query"
            );
        };
        let output = run_palette_pty_until_footer(
            &format!("mode {mode}"),
            command,
            expected_footer,
            assert_no_cpr,
        );
        assert_no_cpr(&output);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn non_new_modes_and_popup_skip_definition_loads_and_unneeded_tput_probes() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let session = workspace.session_name;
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
    let transcript = env.home_root.join("closed-sample.jsonl");
    std::fs::write(&transcript, "{\"type\":\"session\"}\n").unwrap();
    let now = jiff::Timestamp::now();
    let events_log = env.store().paths().events_log.clone();
    let mut started = rimz::agents::AgentLifecycleObservation::new(
        Some("sess-closed-sample".into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    started.agent_name = Some("closed-sample".to_owned());
    started.worktree_path = Some(env.project_root.to_string_lossy().into_owned());
    started.worktree_branch = Some("main".to_owned());
    started.transcript_path = Some(transcript.to_string_lossy().into_owned());
    started.launch.profile = Some("sample".to_owned());
    let mut start_event = rimz::EventEnvelope::agent_lifecycle(
        workspace.workspace_id.clone(),
        &session,
        "claude",
        "rimz.agent-lifecycle",
        &started,
    );
    start_event.timestamp = now - jiff::SignedDuration::from_secs(120);
    rimz::store::event_log::append(&events_log, &start_event).unwrap();
    let ended = rimz::agents::AgentLifecycleObservation::new(
        Some("sess-closed-sample".into()),
        rimz::agents::LifecycleSignal::Ended,
    );
    let mut end_event = rimz::EventEnvelope::agent_lifecycle(
        workspace.workspace_id.clone(),
        &session,
        "claude",
        "rimz.agent-lifecycle",
        &ended,
    );
    end_event.timestamp = now - jiff::SignedDuration::from_secs(60);
    rimz::store::event_log::append(&events_log, &end_event).unwrap();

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

    #[derive(Clone, Copy, PartialEq)]
    enum ClosedLoad {
        Listed,
        Unlisted,
        Skipped,
    }
    let cases: [(&str, &std::path::Path, Vec<&str>, &str, ClosedLoad); 5] = [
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
            ClosedLoad::Listed,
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
            "$ rimz config set theme.scheme ‹scheme›",
            ClosedLoad::Unlisted,
        ),
        (
            "keys-pinned",
            &env.home_root,
            vec![
                "palette",
                "--mode",
                "keys",
                "--session-name",
                &session,
                "--mux",
                "tmux",
            ],
            "$ rimz sidebar focus --toggle",
            ClosedLoad::Skipped,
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
            ClosedLoad::Skipped,
        ),
        (
            "cards-autodetect-mux",
            &env.project_root,
            vec!["palette", "--mode", "cards"],
            "esc close",
            ClosedLoad::Listed,
        ),
    ];

    for (label, cwd, args, expected_footer, closed_load) in cases {
        std::fs::write(&loads, "").unwrap();
        std::fs::write(&tput_trace, "").unwrap();
        let mut command = CommandBuilder::new(env.rimz_bin());
        env.pin_pty_command(&mut command);
        command.cwd(cwd);
        command.env("PATH", &path_with_shim);
        command.env("TERM", "xterm-256color");
        command.env_remove("COLORTERM");
        command.env("RIMZ_TEST_MACHINE_CONFIG_LOAD_LOG", &loads);
        command.env("RIMZ_TEST_PALETTE_MARK_FIRST_FRAME", "1");
        command.env("RIMZ_TEST_TPUT_TRACE", &tput_trace);
        command.args(args);
        run_palette_pty_until(
            label,
            command,
            |screen| {
                let footer_ready = screen
                    .lines()
                    .next_back()
                    .is_some_and(|line| line.contains(expected_footer));
                match closed_load {
                    ClosedLoad::Listed => {
                        screen.contains("CLOSED")
                            && screen.contains("@sample")
                            && screen.contains("⏎ reopen")
                    }
                    ClosedLoad::Unlisted => {
                        footer_ready
                            && std::fs::read_to_string(&loads)
                                .is_ok_and(|log| log.lines().any(|line| line == "strict"))
                    }
                    ClosedLoad::Skipped => footer_ready,
                }
            },
            |_| {},
        );

        let load_log = std::fs::read_to_string(&loads).unwrap();
        let entries: Vec<&str> = load_log.lines().collect();
        if closed_load != ClosedLoad::Skipped {
            assert_eq!(
                entries.first().copied(),
                Some("first-frame"),
                "{label}: full machine-config load ran before first frame: {entries:?}"
            );
            assert!(
                entries[1..].contains(&"strict"),
                "{label}: seeded profiled closed row must trigger post-first-frame config load: {entries:?}"
            );
        } else {
            assert_eq!(
                entries,
                vec!["first-frame"],
                "{label}: unexpected full machine-config load: {entries:?}"
            );
        }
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

#[cfg(unix)]
#[test]
fn palette_unmanaged_worktree_ask_declines_on_no_and_enters_on_yes() {
    let env = crate::agent_launch::team_worktree_launch_env();
    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[mux]\ndefault = 'zellij'\n",
    )
    .unwrap();
    let worktree = env.home_root.join("project-worktrees").join("old-spike");
    let worktree_arg = worktree.to_str().expect("utf8 unmanaged worktree path");
    crate::common::git::git(
        &env.project_root,
        &["worktree", "add", "-b", "old-spike", worktree_arg],
    );
    std::fs::write(worktree.join("README.md"), "unfinished work\n").unwrap();
    std::fs::write(worktree.join("notes.txt"), "user scratch\n").unwrap();
    crate::common::trust_claude_project(&env, &worktree);

    let shim = crate::common::write_env_dump_shim(&env, "claude");
    let workspace = env.resolve_workspace(&env.project_root);
    crate::common::room::seed_live_zellij_room(
        &env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 30,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
    command.env(
        "SHELL",
        crate::common::write_fake_login_shell(&env, "rimz-test-sh", &[]),
    );
    command.env("ZELLIJ_SESSION_NAME", &workspace.session_name);
    command.env("PATH", crate::common::path_with_front(&shim));
    command.env("RIMZ_TEST_AGENT_ENV_DUMP", env.home_root.join("agent-env"));
    command.env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim());
    command.env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"));
    command.env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1");
    command.env(
        "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
        "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_3 claude\n",
    );
    command.env(
        "RIMZ_TEST_ZELLIJ_LIST_PANES",
        r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},{"id":3,"is_plugin":false,"tab_id":2,"title":"claude","pane_command":"claude"}]"#,
    );
    command.env(
        "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
        format!("{} [Created 1s ago]\n", workspace.session_name),
    );
    command.args([
        "palette",
        "--mode",
        "new",
        "--session-name",
        &workspace.session_name,
        "--mux",
        "zellij",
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

    let wait_screen = |child: &mut Box<dyn portable_pty::Child + Send + Sync>,
                       label: &str,
                       pred: &dyn Fn(&str) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let output = captured.lock().unwrap().clone();
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(30).unwrap(),
                NonZeroU16::new(100).unwrap(),
                0,
            );
            parser.process(&output);
            let screen = parser.screen().contents();
            if pred(&screen) {
                return screen;
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("{label}: palette exited unexpectedly ({status:?}); screen:\n{screen}");
            }
            assert!(
                Instant::now() < deadline,
                "{label}: timed out waiting on screen:\n{screen}"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    wait_screen(&mut child, "new-mode load", &|screen| {
        screen.contains("worker") && screen.contains("$ rimz agents launch")
    });

    writer.write_all(b"worker -w old-spike").unwrap();
    writer.flush().unwrap();
    wait_screen(&mut child, "unmanaged preview settled", &|screen| {
        screen.contains("$ rimz agents launch worker -w old-spike")
            && screen.contains("not managed")
    });

    let outside_paste_burst = Duration::from_millis(20);
    std::thread::sleep(outside_paste_burst);
    writer.write_all(b"\r").unwrap();
    writer.flush().unwrap();
    wait_screen(&mut child, "first unmanaged ask", &|screen| {
        screen.contains("THE LAUNCH ASKS")
            && screen.contains("yes, enter old-spike")
            && screen.contains("waiting on your answer; nothing has changed yet")
    });
    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());

    writer.write_all(b"n").unwrap();
    writer.flush().unwrap();
    wait_screen(&mut child, "declined returns to form", &|screen| {
        screen.contains("launch aborted; nothing changed") && !screen.contains("THE LAUNCH ASKS")
    });
    assert!(child.try_wait().unwrap().is_none());
    assert!(env.store().snapshot_cached().unwrap().agents.is_empty());
    assert!(!env.runtime_paths().palette_last_launch_path().exists());
    assert!(
        rimz::worktree::read_marker_for_worktree(&worktree)
            .expect("read marker after decline")
            .is_none()
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("README.md")).unwrap(),
        "unfinished work\n"
    );

    std::thread::sleep(outside_paste_burst);
    writer.write_all(b"\r").unwrap();
    writer.flush().unwrap();
    wait_screen(&mut child, "second unmanaged ask", &|screen| {
        screen.contains("THE LAUNCH ASKS") && screen.contains("yes, enter old-spike")
    });

    std::thread::sleep(Duration::from_millis(300));
    writer.write_all(b"y").unwrap();
    writer.flush().unwrap();
    let exit_deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < exit_deadline,
            "palette did not exit after accepting unmanaged ask"
        );
        std::thread::sleep(Duration::from_millis(15));
    };
    drop(writer);
    drop(pair.master);
    let _ = reader_thread.join();

    assert!(status.success(), "accepted launch must exit 0: {status:?}");
    assert!(
        !env.store().snapshot_cached().unwrap().agents.is_empty(),
        "accepted launch must record the new agent"
    );
    assert!(
        env.runtime_paths().palette_last_launch_path().exists(),
        "accepted launch must write last-launch.json"
    );
    assert!(
        rimz::worktree::read_marker_for_worktree(&worktree)
            .expect("read marker after accept")
            .is_none(),
        "entering an unmanaged worktree must not adopt it"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("README.md")).unwrap(),
        "unfinished work\n"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("notes.txt")).unwrap(),
        "user scratch\n"
    );
}

#[cfg(unix)]
#[test]
fn palette_output_view_honors_columns_in_child_pipe() {
    let env = Env::new();
    env.record(&env.project_root);
    let workspace = env.resolve_workspace(&env.project_root);
    let session = workspace.session_name.clone();
    let launch = rimz::agents::LaunchParams {
        lane: Some(rimz::worktree::own_lane(
            &env.project_root,
            &env.project_root,
        )),
        ..Default::default()
    };
    let description = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma";
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_launched(
            workspace.workspace_id.clone(),
            &session,
            &rimz::ids::AgentKind::new_unchecked("claude"),
            rimz::store::event::AgentLaunchPayload {
                system_prompt_digest: None,
                agent_id: rimz::ids::AgentSessionId::from("k3-session-1"),
                launch_id: Some(rimz::ids::AgentSessionId::from("k3-launch-1")),
                agent_name: "planner".to_owned(),
                agent_name_explicit: true,
                launch: launch.clone(),
                state: rimz::store::event::AgentLaunchState::Bound,
                run_id: None,
                pane_id: None,
                runtime_owner: None,
                worktree_path: Some(env.project_root.display().to_string()),
                worktree_branch: Some("planner".to_owned()),
                prompt: None,
                description: Some(description.to_owned()),
            },
        ))
        .unwrap();
    let mut observation = rimz::agents::AgentLifecycleObservation::new(
        Some("k3-session-1".into()),
        rimz::agents::LifecycleSignal::Registered,
    );
    observation.agent_name = Some("planner".to_owned());
    observation.launch_id = Some("k3-launch-1".into());
    observation.launch = launch;
    observation.pane_id = Some(rimz::ids::PaneId::parse("zellij:terminal_3").unwrap());
    env.store()
        .append_event(&rimz::store::event::EventEnvelope::agent_lifecycle(
            workspace.workspace_id,
            &session,
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let mut pane =
        rimz::pane::PaneRef::from_id(rimz::ids::PaneId::parse("zellij:terminal_3").unwrap());
    pane.session_name = session.clone();
    pane.title = Some("claude".to_owned());
    pane.command = Some("claude".to_owned());
    pane.cwd = Some(env.project_root.display().to_string());
    let frame = rimz::sidebar::frame::assemble_frame(
        vec![pane],
        rimz::utils::time::unix_now_ms(),
        &session,
    );
    std::fs::write(
        env.runtime_paths().pane_frame_path(),
        serde_json::to_vec(&frame).unwrap(),
    )
    .unwrap();

    let capture_at = |cols: u16, rows: u16| -> String {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                ..Default::default()
            })
            .unwrap();
        let mut command = CommandBuilder::new(env.rimz_bin());
        env.pin_pty_command(&mut command);
        command.cwd(&env.project_root);
        command.env("ZELLIJ_SESSION_NAME", &session);
        command.env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim());
        command.env("RIMZ_TEST_ZELLIJ_LOG", env.home_root.join("mux.log"));
        command.env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1");
        command.env(
            "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
            format!("{session} [Created 1s ago]\n"),
        );
        command.env(
            "RIMZ_TEST_ZELLIJ_LIST_PANES",
            r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},{"id":3,"is_plugin":false,"tab_id":2,"title":"claude","pane_command":"claude"}]"#,
        );
        command.args([
            "palette",
            "--mode",
            "commands",
            "--session-name",
            &session,
            "--mux",
            "zellij",
        ]);
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let terminal = FakeTerminal::new(pair.master, Duration::ZERO, Answers::StatusOnly);
        let wait = |label: &str, pred: &dyn Fn(&str) -> bool| -> String {
            let deadline = Instant::now() + Duration::from_secs(15);
            loop {
                let mut parser = vt100::Parser::new(
                    NonZeroU16::new(rows).unwrap(),
                    NonZeroU16::new(cols).unwrap(),
                    0,
                );
                parser.process(&terminal.output());
                let screen = parser.screen().contents();
                if pred(&screen) {
                    return screen;
                }
                assert!(
                    Instant::now() < deadline,
                    "{label} ({cols}x{rows}) timed out:\n{screen}"
                );
                std::thread::sleep(Duration::from_millis(15));
            }
        };

        wait("commands ready", &|screen| screen.contains("[> Commands]"));
        terminal.write(b"agents list");
        wait("agents list selected", &|screen| {
            screen.contains("> agents list") && screen.contains("$ rimz agents list")
        });
        std::thread::sleep(Duration::from_millis(50));
        terminal.write(b"\r");
        let output_screen = wait("agents list output done", &|screen| {
            screen.contains("agents list › output") && screen.contains("exit 0")
        });
        terminal.write(b"\x03");
        assert!(child.wait().unwrap().success());
        terminal.finish();
        output_screen
    };

    let narrow = capture_at(80, 24);
    let wide = capture_at(120, 24);
    let narrow_desc = narrow
        .lines()
        .find(|line| line.contains("alpha beta gamma"))
        .unwrap_or_else(|| panic!("80-col output missing description line:\n{narrow}"));
    let wide_desc = wide
        .lines()
        .find(|line| line.contains("alpha beta gamma"))
        .unwrap_or_else(|| panic!("120-col output missing description line:\n{wide}"));
    assert!(
        !narrow.contains('↪'),
        "K3: 80-col agents list should honor COLUMNS=78 with word wrap and no hard wrap marker:\n{narrow}"
    );
    assert!(
        !narrow_desc.contains("rho sigma"),
        "K3: at 80 cols (COLUMNS=78) the 93-char description should word-wrap across lines:\n{narrow}"
    );
    assert!(
        narrow.contains("rho sigma"),
        "K3: wrapped continuation of description must still appear in 80-col output:\n{narrow}"
    );
    assert!(
        wide_desc.contains("rho sigma"),
        "K3: at 120 cols (COLUMNS=118) the 93-char description should stay on one line:\n{wide}"
    );
    assert!(
        wide_desc.trim_end().chars().count() > narrow_desc.trim_end().chars().count(),
        "K3: 120-col description line must render wider than 80-col line:\nwide:   {wide_desc:?}\nnarrow: {narrow_desc:?}"
    );
}

#[cfg(unix)]
#[test]
fn palette_output_view_cancels_events_follow_on_esc_and_returns() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
    command.env("RIMZ_EVENTS_POLL_MS", "50");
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
    let wait = |label: &str, pred: &dyn Fn(&str) -> bool| -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(24).unwrap(),
                NonZeroU16::new(100).unwrap(),
                0,
            );
            parser.process(&terminal.output());
            let screen = parser.screen().contents();
            if pred(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "{label} timed out:\n{screen}");
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    wait("commands ready", &|screen| screen.contains("[> Commands]"));
    terminal.write(b"events follow");
    wait("events follow selected", &|screen| {
        screen.contains("> events follow") && screen.contains("$ rimz events follow")
    });
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"\r");
    wait("events follow running", &|screen| {
        screen.contains("events follow › output") && screen.contains("following")
    });

    let cancel_started = Instant::now();
    terminal.write(b"\x1b");
    let canceled = wait("events follow canceled", &|screen| {
        screen.contains("■ canceled")
    });
    assert!(
        cancel_started.elapsed() < Duration::from_secs(2),
        "K4: SIGINT should stop rimz events follow cleanly before 2s SIGTERM escalation"
    );
    assert!(
        !canceled.contains("■ killed"),
        "K4: clean SIGINT exit must report canceled, not killed:\n{canceled}"
    );
    assert!(
        canceled.contains("events follow › output"),
        "first Esc while running must stay in output view:\n{canceled}"
    );

    terminal.write(b"\x1b");
    let back = wait("second Esc returns to commands", &|screen| {
        !screen.contains("events follow › output") && screen.contains("> events follow")
    });
    assert!(
        back.contains("[> Commands]"),
        "must stay on Commands tab:\n{back}"
    );

    terminal.write(b"\x03");
    assert!(child.wait().unwrap().success());
    terminal.finish();
}

#[cfg(unix)]
#[test]
fn palette_terminal_handoff_runs_command_and_returns_preserving_state() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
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
    let wait_screen = |label: &str, pred: &dyn Fn(&str) -> bool| -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(24).unwrap(),
                NonZeroU16::new(100).unwrap(),
                0,
            );
            parser.process(&terminal.output());
            let screen = parser.screen().contents();
            if pred(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "{label} timed out:\n{screen}");
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    let wait_raw = |label: &str, needle: &str| -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let raw = String::from_utf8_lossy(&terminal.output()).into_owned();
            if raw.contains(needle) {
                return raw;
            }
            assert!(
                Instant::now() < deadline,
                "{label} timed out waiting for {needle:?}:\n{raw}"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    wait_screen("commands ready", &|screen| screen.contains("[> Commands]"));
    terminal.write(b"notes add handoff handoff-check");
    wait_screen("notes add selected", &|screen| {
        screen.contains("> notes add handoff handoff-check")
            && screen.contains("$ rimz notes add handoff handoff-check")
    });
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"\r");

    wait_raw(
        "handoff header",
        "\x1b[?1049l$ rimz notes add handoff handoff-check",
    );
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"handoff note body\n\x04");

    wait_raw("handoff exit banner", "any key returns to the palette");
    let raw = String::from_utf8_lossy(&terminal.output()).into_owned();
    assert!(
        raw.contains("exited 0"),
        "terminal handoff must show exited 0 in banner:\n{raw}"
    );

    terminal.write(b" ");
    let returned = wait_screen("returned to palette", &|screen| {
        screen.contains("[> Commands]") && screen.contains("> notes add handoff handoff-check")
    });
    assert!(
        returned.contains("$ rimz notes add handoff handoff-check"),
        "returned palette must preserve selection and footer command:\n{returned}"
    );

    terminal.write(b"\x03");
    assert!(child.wait().unwrap().success());
    terminal.finish();
}

#[cfg(unix)]
#[test]
fn palette_keys_mode_and_commands_keys_row_switch_tabs() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
    command.args([
        "palette",
        "--mode",
        "keys",
        "--session-name",
        &session,
        "--mux",
        "tmux",
    ]);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let terminal = FakeTerminal::new(pair.master, Duration::ZERO, Answers::StatusOnly);
    let wait_keys = |label: &str, pred: &dyn Fn(&str) -> bool| -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(24).unwrap(),
                NonZeroU16::new(100).unwrap(),
                0,
            );
            parser.process(&terminal.output());
            let screen = parser.screen().contents();
            if pred(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "{label} timed out:\n{screen}");
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    let keys_screen = wait_keys("keys tab ready", &|screen| {
        screen.contains("[? Keys]") && screen.contains("room style native:")
    });
    assert!(
        keys_screen.contains("Sidebar focus") && keys_screen.contains("IN THE SIDEBAR"),
        "native keys tab must render bound room keys and sidebar group:\n{keys_screen}"
    );
    terminal.write(b"focus");
    let filtered = wait_keys("keys filtered", &|screen| {
        screen.contains("? focus") && screen.contains("Sidebar focus")
    });
    assert!(
        filtered.contains("$ rimz sidebar focus --toggle"),
        "filtered keys row must keep rimz command footer:\n{filtered}"
    );
    terminal.write(b"\x03");
    assert!(child.wait().unwrap().success());
    terminal.finish();

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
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
    let wait_cmd = |label: &str, pred: &dyn Fn(&str) -> bool| -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(24).unwrap(),
                NonZeroU16::new(100).unwrap(),
                0,
            );
            parser.process(&terminal.output());
            let screen = parser.screen().contents();
            if pred(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "{label} timed out:\n{screen}");
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    wait_cmd("commands ready", &|screen| {
        screen.contains("[> Commands]")
            && screen.contains("OPEN AND CONNECT ROOMS")
            && screen.contains("$ rimz config set theme.scheme ‹scheme›")
    });
    terminal.write(b"keys");
    wait_cmd("keys command row selected", &|screen| {
        screen.contains("> keys") && screen.contains("opens the Keys tab")
    });
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"\r");
    let switched = wait_cmd("switched to Keys tab", &|screen| {
        screen.contains("[? Keys]") && screen.contains("room style native:")
    });
    assert!(
        switched.contains("Sidebar focus"),
        "Commands keys row must switch in place to Keys tab:\n{switched}"
    );
    terminal.write(b"\x03");
    assert!(child.wait().unwrap().success());
    terminal.finish();
}

#[cfg(unix)]
#[test]
fn palette_quick_settings_write_config_and_offer_reload() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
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
    let wait = |label: &str, pred: &dyn Fn(&str) -> bool| -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(24).unwrap(),
                NonZeroU16::new(100).unwrap(),
                0,
            );
            parser.process(&terminal.output());
            let screen = parser.screen().contents();
            if pred(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "{label} timed out:\n{screen}");
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    wait("commands settings ready", &|screen| {
        screen.contains("[> Commands]")
            && screen.contains("SETTINGS")
            && screen.contains("$ rimz config set theme.scheme ‹scheme›")
    });
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"\r");
    wait("theme picker open", &|screen| {
        screen.contains("Theme › scheme:") && screen.contains("THEME")
    });
    terminal.write(b"Catppuccin Mocha");
    wait("catppuccin mocha selected", &|screen| {
        screen.contains("$ rimz config set theme.scheme 'Catppuccin Mocha'")
    });
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"\r");
    let theme_saved = wait("theme saved notice", &|screen| {
        screen.contains("✓ Theme Catppuccin Mocha · sidebars repaint within 2 s")
            && !screen.contains("Theme › scheme:")
    });
    assert!(
        theme_saved.contains("Catppuccin Mocha"),
        "Theme row must refresh to Catppuccin Mocha:\n{theme_saved}"
    );
    let theme_toml = std::fs::read_to_string(env.rimz_home().join("theme.toml")).unwrap();
    assert!(
        theme_toml.contains("scheme = \"Catppuccin Mocha\""),
        "theme.toml must persist Catppuccin Mocha:\n{theme_toml}"
    );

    terminal.write(b"room style");
    wait("room style selected", &|screen| {
        screen.contains("> room style") && screen.contains("$ rimz config set room.style ‹style›")
    });
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"\r");
    wait("room style picker open", &|screen| {
        screen.contains("Room style › style:")
    });
    terminal.write(b"rimz");
    wait("room style rimz highlighted", &|screen| {
        screen.contains("$ rimz config set room.style rimz")
    });
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"\r");
    let reload_offered = wait("room style saved and reload offered", &|screen| {
        screen.contains("✓ Room style rimz · open rooms rebind on reload")
            && screen.contains("↻ reload")
            && screen.contains("$ rimz reload")
    });
    assert!(
        reload_offered.contains("rebind open rooms now"),
        "reload row must appear after room style change:\n{reload_offered}"
    );
    let config_toml = std::fs::read_to_string(env.rimz_home().join("config.toml")).unwrap();
    assert!(
        config_toml.contains("style = \"rimz\""),
        "config.toml must persist room.style = rimz:\n{config_toml}"
    );

    terminal.write(b"\x03");
    assert!(child.wait().unwrap().success());
    terminal.finish();
}

#[cfg(unix)]
fn assert_mouse_capture_suspended_around_handoff(
    raw: &str,
    start_marker: &str,
    end_marker: &str,
    label: &str,
) {
    const ENABLE_MOUSE: &str = "\x1b[?1000h\x1b[?1006h";
    const DISABLE_MOUSE: &str = "\x1b[?1006l\x1b[?1000l";

    let start_idx = raw
        .find(start_marker)
        .unwrap_or_else(|| panic!("{label}: missing start marker {start_marker:?}"));
    let end_rel = raw[start_idx..]
        .find(end_marker)
        .unwrap_or_else(|| panic!("{label}: missing end marker {end_marker:?}"));
    let end_idx = start_idx + end_rel + end_marker.len();

    let before = &raw[..start_idx];
    let during = &raw[start_idx..end_idx];
    let after = &raw[end_idx..];

    let enable_before = before
        .find(ENABLE_MOUSE)
        .unwrap_or_else(|| panic!("{label}: mouse capture was never enabled before handoff"));
    let disable_before = before[enable_before + ENABLE_MOUSE.len()..]
        .rfind(DISABLE_MOUSE)
        .map(|idx| enable_before + ENABLE_MOUSE.len() + idx)
        .unwrap_or_else(|| panic!("{label}: mouse capture was not suspended before handoff"));
    assert!(
        !before[disable_before + DISABLE_MOUSE.len()..].contains(ENABLE_MOUSE),
        "{label}: mouse capture was re-enabled before handoff started"
    );
    assert!(
        !during.contains(ENABLE_MOUSE),
        "{label}: mouse capture was active during handoff"
    );
    let resume_after = after
        .find(ENABLE_MOUSE)
        .unwrap_or_else(|| panic!("{label}: mouse capture was not resumed after handoff"));
    assert!(
        after[resume_after + ENABLE_MOUSE.len()..].contains(DISABLE_MOUSE),
        "{label}: mouse capture was not disabled on exit after resume"
    );
}

#[cfg(unix)]
#[test]
fn palette_suspends_and_resumes_mouse_capture_around_terminal_and_editor_handoffs() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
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
    let wait_screen = |term: &FakeTerminal, rows: u16, label: &str, pred: &dyn Fn(&str) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(rows).unwrap(),
                NonZeroU16::new(100).unwrap(),
                0,
            );
            parser.process(&term.output());
            let screen = parser.screen().contents();
            if pred(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "{label} timed out:\n{screen}");
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    let wait_raw = |term: &FakeTerminal, label: &str, needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let raw = String::from_utf8_lossy(&term.output()).into_owned();
            if raw.contains(needle) {
                return raw;
            }
            assert!(
                Instant::now() < deadline,
                "{label} timed out waiting for {needle:?}:\n{raw}"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    wait_screen(&terminal, 24, "commands ready", &|screen| {
        screen.contains("[> Commands]")
    });
    terminal.write(b"notes add handoff capture-check");
    wait_screen(&terminal, 24, "notes add selected", &|screen| {
        screen.contains("> notes add handoff capture-check")
            && screen.contains("$ rimz notes add handoff capture-check")
    });
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"\r");
    const HANDOFF_HEADER_AFTER_LEAVING_ALTERNATE_SCREEN: &str =
        "\x1b[?1049l$ rimz notes add handoff capture-check";
    wait_raw(
        &terminal,
        "handoff header",
        HANDOFF_HEADER_AFTER_LEAVING_ALTERNATE_SCREEN,
    );
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"handoff body\n\x04");
    wait_raw(
        &terminal,
        "handoff exit banner",
        "any key returns to the palette",
    );
    terminal.write(b" ");
    wait_screen(&terminal, 24, "returned to commands", &|screen| {
        screen.contains("[> Commands]") && screen.contains("> notes add handoff capture-check")
    });
    terminal.write(b"\x03");
    assert!(child.wait().unwrap().success());
    let term_raw = String::from_utf8_lossy(&terminal.finish()).into_owned();
    assert_mouse_capture_suspended_around_handoff(
        &term_raw,
        HANDOFF_HEADER_AFTER_LEAVING_ALTERNATE_SCREEN,
        "any key returns to the palette",
        "terminal handoff",
    );

    let editor_env = crate::agent_launch::team_worktree_launch_env();
    std::fs::write(
        editor_env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[mux]\ndefault = 'zellij'\n",
    )
    .unwrap();
    let editor_script = editor_env.home_root.join("fake-editor.sh");
    std::fs::write(
        &editor_script,
        "#!/bin/sh\nprintf 'RIMZ_EDITOR_HANDOFF_MARKER\\n'\nprintf 'edited from handoff\\n' > \"$1\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&editor_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let shim = crate::common::write_env_dump_shim(&editor_env, "claude");
    let workspace = editor_env.resolve_workspace(&editor_env.project_root);
    crate::common::room::seed_live_zellij_room(
        &editor_env.runtime_paths(),
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );

    let editor_pair = native_pty_system()
        .openpty(PtySize {
            rows: 30,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut editor_cmd = CommandBuilder::new(editor_env.rimz_bin());
    editor_env.pin_pty_command(&mut editor_cmd);
    editor_cmd.cwd(&editor_env.project_root);
    editor_cmd.env(
        "SHELL",
        crate::common::write_fake_login_shell(&editor_env, "rimz-test-sh", &[]),
    );
    editor_cmd.env("VISUAL", &editor_script);
    editor_cmd.env("EDITOR", &editor_script);
    editor_cmd.env("ZELLIJ_SESSION_NAME", &workspace.session_name);
    editor_cmd.env("PATH", crate::common::path_with_front(&shim));
    editor_cmd.env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim());
    editor_cmd.env("RIMZ_TEST_ZELLIJ_LOG", editor_env.home_root.join("mux.log"));
    editor_cmd.env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1");
    editor_cmd.env(
        "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
        "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_3 claude\n",
    );
    editor_cmd.env(
        "RIMZ_TEST_ZELLIJ_LIST_PANES",
        r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},{"id":3,"is_plugin":false,"tab_id":2,"title":"claude","pane_command":"claude"}]"#,
    );
    editor_cmd.env(
        "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
        format!("{} [Created 1s ago]\n", workspace.session_name),
    );
    editor_cmd.args([
        "palette",
        "--mode",
        "new",
        "--session-name",
        &workspace.session_name,
        "--mux",
        "zellij",
    ]);
    let mut editor_child = editor_pair.slave.spawn_command(editor_cmd).unwrap();
    drop(editor_pair.slave);
    let editor_term = FakeTerminal::new(editor_pair.master, Duration::ZERO, Answers::StatusOnly);

    wait_screen(&editor_term, 30, "new mode ready", &|screen| {
        screen.contains("worker") && screen.contains("$ rimz agents launch")
    });
    editor_term.write(b"\x1b[Z");
    wait_screen(&editor_term, 30, "prompt editor open", &|screen| {
        screen.contains("› prompt") && screen.contains("PROMPT")
    });
    editor_term.write(b"\x07");
    wait_screen(&editor_term, 30, "editor text applied", &|screen| {
        screen.contains("edited from handoff")
    });
    editor_term.write(b"\x03");
    assert!(editor_child.wait().unwrap().success());
    let editor_raw = String::from_utf8_lossy(&editor_term.finish()).into_owned();
    assert_mouse_capture_suspended_around_handoff(
        &editor_raw,
        "RIMZ_EDITOR_HANDOFF_MARKER",
        "RIMZ_EDITOR_HANDOFF_MARKER",
        "editor handoff",
    );
}

#[cfg(unix)]
#[test]
fn in_terminal_palette_does_not_bind_tab_select_socket() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;
    let runtime = env.runtime_paths();
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
    command.env("ZELLIJ_PANE_ID", "3");
    command.args([
        "palette",
        "--mode",
        "commands",
        "--session-name",
        &session,
        "--mux",
        "zellij",
    ]);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let terminal = FakeTerminal::new(pair.master, Duration::ZERO, Answers::StatusOnly);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let mut parser = vt100::Parser::new(
            NonZeroU16::new(24).unwrap(),
            NonZeroU16::new(100).unwrap(),
            0,
        );
        parser.process(&terminal.output());
        let screen = parser.screen().contents();
        if screen.contains("[> Commands]") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "commands ready timed out:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    let palette_sockets: Vec<_> = std::fs::read_dir(&runtime.sock_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("palette") && name.ends_with(".sock"))
        .collect();
    terminal.write(b"\x03");
    assert!(child.wait().unwrap().success());
    terminal.finish();
    assert!(
        palette_sockets.is_empty(),
        "in-terminal palette must not bind a tab-select socket: {palette_sockets:?}"
    );

    let popup_pane = rimz::ids::PaneId::from_parts(rimz::ids::MuxName::Zellij, "terminal_3");
    let expected_sock = runtime.palette_socket_path(&popup_pane);
    let pair2 = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut popup_cmd = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut popup_cmd);
    popup_cmd.cwd(&env.project_root);
    popup_cmd.env("ZELLIJ_PANE_ID", "3");
    popup_cmd.args([
        "palette",
        "--mode",
        "commands",
        "--session-name",
        &session,
        "--mux",
        "zellij",
        "--popup-child",
    ]);
    let mut popup_child = pair2.slave.spawn_command(popup_cmd).unwrap();
    drop(pair2.slave);
    let popup_term = FakeTerminal::new(pair2.master, Duration::ZERO, Answers::StatusOnly);
    let deadline2 = Instant::now() + Duration::from_secs(15);
    loop {
        let mut parser = vt100::Parser::new(
            NonZeroU16::new(24).unwrap(),
            NonZeroU16::new(100).unwrap(),
            0,
        );
        parser.process(&popup_term.output());
        let screen = parser.screen().contents();
        if screen.contains("[> Commands]") {
            break;
        }
        assert!(
            Instant::now() < deadline2,
            "popup child commands ready timed out:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        expected_sock.exists(),
        "popup child must bind its per-pane tab-select socket at {}",
        expected_sock.display()
    );
    popup_term.write(b"\x03");
    assert!(popup_child.wait().unwrap().success());
    popup_term.finish();
    assert!(
        !expected_sock.exists(),
        "popup child must unlink its per-pane socket on exit"
    );
}

#[cfg(unix)]
#[test]
fn tab_select_queued_during_editor_and_terminal_handoffs_is_discarded_on_return() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixDatagram;

    let send_tab = |sock: &std::path::Path, tab: &str| {
        let sender = UnixDatagram::unbound().expect("unbound sender");
        let payload = format!(r#"{{"tab":"{tab}"}}"#);
        sender
            .send_to(payload.as_bytes(), sock)
            .expect("send tab-select datagram");
    };
    let wait_screen = |term: &FakeTerminal, rows: u16, label: &str, pred: &dyn Fn(&str) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(rows).unwrap(),
                NonZeroU16::new(100).unwrap(),
                0,
            );
            parser.process(&term.output());
            let screen = parser.screen().contents();
            if pred(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "{label} timed out:\n{screen}");
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    let wait_raw = |term: &FakeTerminal, label: &str, needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let raw = String::from_utf8_lossy(&term.output()).into_owned();
            if raw.contains(needle) {
                return raw;
            }
            assert!(
                Instant::now() < deadline,
                "{label} timed out waiting for {needle:?}:\n{raw}"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;
    let runtime = env.runtime_paths();
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut command = CommandBuilder::new(env.rimz_bin());
    env.pin_pty_command(&mut command);
    command.cwd(&env.project_root);
    command.env("ZELLIJ_PANE_ID", "7");
    command.args([
        "palette",
        "--mode",
        "commands",
        "--session-name",
        &session,
        "--mux",
        "zellij",
        "--popup-child",
    ]);
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);
    let terminal = FakeTerminal::new(pair.master, Duration::ZERO, Answers::StatusOnly);
    wait_screen(&terminal, 24, "commands ready", &|screen| {
        screen.contains("[> Commands]")
    });
    let term_pane = rimz::ids::PaneId::from_parts(rimz::ids::MuxName::Zellij, "terminal_7");
    let term_sock = runtime.palette_socket_path(&term_pane);
    assert!(term_sock.exists(), "palette socket must exist while open");

    terminal.write(b"notes add handoff b4-drop");
    wait_screen(&terminal, 24, "notes add selected", &|screen| {
        screen.contains("> notes add handoff b4-drop")
            && screen.contains("$ rimz notes add handoff b4-drop")
    });
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"\r");
    wait_screen(&terminal, 24, "handoff header", &|screen| {
        !screen.contains("[> Commands]") && screen.contains("$ rimz notes add handoff b4-drop")
    });
    send_tab(&term_sock, "cards");
    std::thread::sleep(Duration::from_millis(50));
    terminal.write(b"handoff body\n\x04");
    wait_raw(
        &terminal,
        "handoff exit banner",
        "any key returns to the palette",
    );
    terminal.write(b" ");
    wait_screen(&terminal, 24, "returned to commands", &|screen| {
        screen.contains("> notes add handoff b4-drop")
            && !screen.contains("any key returns to the palette")
    });
    std::thread::sleep(Duration::from_millis(400));
    let mut parser = vt100::Parser::new(
        NonZeroU16::new(24).unwrap(),
        NonZeroU16::new(100).unwrap(),
        0,
    );
    parser.process(&terminal.output());
    let after_term = parser.screen().contents();
    terminal.write(b"\x03");
    assert!(child.wait().unwrap().success());
    terminal.finish();
    assert!(
        after_term.contains("[> Commands]") && !after_term.contains("[Agents]"),
        "datagram queued during terminal handoff must be discarded on return:\n{after_term}"
    );

    let editor_env = crate::agent_launch::team_worktree_launch_env();
    std::fs::write(
        editor_env.rimz_home().join("config.toml"),
        "[agents]\nisolation = 'host'\n[mux]\ndefault = 'zellij'\n",
    )
    .unwrap();
    let started_flag = editor_env.home_root.join("editor-started");
    let release_flag = editor_env.home_root.join("editor-release");
    let editor_script = editor_env.home_root.join("fake-editor-b4.sh");
    std::fs::write(
        &editor_script,
        format!(
            "#!/bin/sh\ntouch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.02; done\nprintf 'edited from handoff\\n' > \"$1\"\n",
            started_flag.display(),
            release_flag.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&editor_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let shim = crate::common::write_env_dump_shim(&editor_env, "claude");
    let workspace = editor_env.resolve_workspace(&editor_env.project_root);
    let editor_runtime = editor_env.runtime_paths();
    crate::common::room::seed_live_zellij_room(
        &editor_runtime,
        &workspace.session_name,
        serde_json::from_str(crate::common::room::MATERIALIZED_ROOM_PANES).unwrap(),
    );
    let editor_pair = native_pty_system()
        .openpty(PtySize {
            rows: 30,
            cols: 100,
            ..Default::default()
        })
        .unwrap();
    let mut editor_cmd = CommandBuilder::new(editor_env.rimz_bin());
    editor_env.pin_pty_command(&mut editor_cmd);
    editor_cmd.cwd(&editor_env.project_root);
    editor_cmd.env(
        "SHELL",
        crate::common::write_fake_login_shell(&editor_env, "rimz-test-sh", &[]),
    );
    editor_cmd.env("VISUAL", &editor_script);
    editor_cmd.env("EDITOR", &editor_script);
    editor_cmd.env("ZELLIJ_SESSION_NAME", &workspace.session_name);
    editor_cmd.env("ZELLIJ_PANE_ID", "8");
    editor_cmd.env("PATH", crate::common::path_with_front(&shim));
    editor_cmd.env("RIMZ_ZELLIJ_BIN", crate::common::zellij_trace_shim());
    editor_cmd.env("RIMZ_TEST_ZELLIJ_LOG", editor_env.home_root.join("mux.log"));
    editor_cmd.env("RIMZ_TEST_ZELLIJ_VERSION", "0.45.1");
    editor_cmd.env(
        "RIMZ_TEST_ZELLIJ_LIST_CLIENTS",
        "CLIENT_ID ZELLIJ_PANE_ID RUNNING_COMMAND\n1 terminal_3 claude\n",
    );
    editor_cmd.env(
        "RIMZ_TEST_ZELLIJ_LIST_PANES",
        r#"[{"id":1,"is_plugin":false,"tab_id":1,"title":"sh"},{"id":3,"is_plugin":false,"tab_id":2,"title":"claude","pane_command":"claude"}]"#,
    );
    editor_cmd.env(
        "RIMZ_TEST_ZELLIJ_LIST_SESSIONS",
        format!("{} [Created 1s ago]\n", workspace.session_name),
    );
    editor_cmd.args([
        "palette",
        "--mode",
        "new",
        "--session-name",
        &workspace.session_name,
        "--mux",
        "zellij",
        "--popup-child",
    ]);
    let mut editor_child = editor_pair.slave.spawn_command(editor_cmd).unwrap();
    drop(editor_pair.slave);
    let editor_term = FakeTerminal::new(editor_pair.master, Duration::ZERO, Answers::StatusOnly);

    wait_screen(&editor_term, 30, "new mode ready", &|screen| {
        screen.contains("worker") && screen.contains("$ rimz agents launch")
    });
    let editor_pane = rimz::ids::PaneId::from_parts(rimz::ids::MuxName::Zellij, "terminal_8");
    let editor_sock = editor_runtime.palette_socket_path(&editor_pane);
    assert!(editor_sock.exists(), "editor palette socket must exist");

    editor_term.write(b"\x1b[Z");
    wait_screen(&editor_term, 30, "prompt editor open", &|screen| {
        screen.contains("› prompt") && screen.contains("PROMPT")
    });
    editor_term.write(b"\x07");
    let flag_deadline = Instant::now() + Duration::from_secs(15);
    while !started_flag.exists() {
        assert!(Instant::now() < flag_deadline, "fake editor never started");
        std::thread::sleep(Duration::from_millis(15));
    }
    send_tab(&editor_sock, "cards");
    std::fs::write(&release_flag, b"go").unwrap();
    wait_screen(&editor_term, 30, "editor text applied", &|screen| {
        screen.contains("edited from handoff")
    });
    std::thread::sleep(Duration::from_millis(400));
    let mut parser = vt100::Parser::new(
        NonZeroU16::new(30).unwrap(),
        NonZeroU16::new(100).unwrap(),
        0,
    );
    parser.process(&editor_term.output());
    let after_editor = parser.screen().contents();
    editor_term.write(b"\x03");
    assert!(editor_child.wait().unwrap().success());
    editor_term.finish();
    assert!(
        after_editor.contains("[+ New]")
            && after_editor.contains("edited from handoff")
            && !after_editor.contains("[Agents]"),
        "datagram queued during editor handoff must be discarded on return:\n{after_editor}"
    );
}

#[cfg(unix)]
#[test]
fn palette_applied_keys_record_persists_pending_across_opens_and_clears_on_revert() {
    let env = Env::new();
    env.record(&env.project_root);
    let session = env.resolve_workspace(&env.project_root).session_name;

    std::fs::write(
        env.rimz_home().join("config.toml"),
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"tmux\"\n",
    )
    .unwrap();
    let applied_rimz = rimz::config::MachineConfig::parse_text(
        std::path::Path::new("config.toml"),
        "[room]\nstyle = \"rimz\"\n[keys]\nkeymap = \"rimz\"\n",
        std::path::Path::new("missing-definitions"),
    )
    .unwrap()
    .room_keymap();
    let runtime = env.runtime_paths();
    let tmux_keys_path = runtime
        .root
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tmux-keys.json");
    std::fs::create_dir_all(tmux_keys_path.parent().unwrap()).unwrap();
    let record_json = serde_json::json!({
        "version": 1,
        "applied": {
            "fingerprint": applied_rimz.fingerprint(),
            "keymap_name": applied_rimz.keymap_name(),
            "room_style": applied_rimz.room_style(),
            "applied_at_ms": 1_700_000_000_000u64,
        },
    });
    std::fs::write(
        &tmux_keys_path,
        serde_json::to_vec_pretty(&record_json).unwrap(),
    )
    .unwrap();
    assert!(
        rimz::mux::room_settings::applied_keys(&runtime, rimz::ids::MuxName::Tmux).is_some(),
        "seeded tmux applied-keys record must be readable"
    );

    let spawn_palette = |mode: &str| {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 100,
                ..Default::default()
            })
            .unwrap();
        let mut command = CommandBuilder::new(env.rimz_bin());
        env.pin_pty_command(&mut command);
        command.cwd(&env.project_root);
        command.args([
            "palette",
            "--mode",
            mode,
            "--session-name",
            &session,
            "--mux",
            "tmux",
        ]);
        let child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        let terminal = FakeTerminal::new(pair.master, Duration::ZERO, Answers::StatusOnly);
        (child, terminal)
    };
    let wait = |terminal: &FakeTerminal, label: &str, pred: &dyn Fn(&str) -> bool| -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut parser = vt100::Parser::new(
                NonZeroU16::new(24).unwrap(),
                NonZeroU16::new(100).unwrap(),
                0,
            );
            parser.process(&terminal.output());
            let screen = parser.screen().contents();
            if pred(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "{label} timed out:\n{screen}");
            std::thread::sleep(Duration::from_millis(15));
        }
    };

    let (mut keys_child, keys_term) = spawn_palette("keys");
    let keys_screen = wait(
        &keys_term,
        "reopened Keys shows pending reload",
        &|screen| {
            screen.contains("[? Keys]")
                && screen.contains("↻ reload")
                && screen.contains("room    rimz keymap")
                && screen.contains("saved   tmux keymap")
                && screen.contains("⚠ this room still has the old keys: ↻ reload applies these")
        },
    );
    assert!(keys_screen.contains("$ rimz reload"));
    keys_term.write(b"\x03");
    assert!(keys_child.wait().unwrap().success());
    keys_term.finish();

    let (mut cmds_child, cmds_term) = spawn_palette("commands");
    wait(
        &cmds_term,
        "reopened Commands shows pending reload",
        &|screen| {
            screen.contains("[> Commands]")
                && screen.contains("OPEN AND CONNECT ROOMS")
                && screen.contains("↻ reload")
                && screen.contains("⚠ this room still has the old keys: ↻ reload applies these")
        },
    );
    cmds_term.write(b"keys");
    wait(
        &cmds_term,
        "Commands > keys shows after reload details",
        &|screen| {
            screen.contains("Ctrl+b ? after ↻ reload")
                && screen.contains("Keymap")
                && screen.contains("↻ reload")
        },
    );
    cmds_term.write(b"\x15keymap");
    wait(&cmds_term, "Keymap row highlighted for revert", &|screen| {
        screen.contains("$ rimz config set keys.keymap ‹keymap›")
    });
    std::thread::sleep(Duration::from_millis(50));
    cmds_term.write(b"\r");
    wait(&cmds_term, "Keymap picker open", &|screen| {
        screen.contains("Keymap › keymap:")
    });
    cmds_term.write(b"rimz");
    wait(&cmds_term, "Keymap rimz highlighted", &|screen| {
        screen.contains("$ rimz config set keys.keymap rimz")
    });
    std::thread::sleep(Duration::from_millis(50));
    cmds_term.write(b"\r");
    wait(
        &cmds_term,
        "reverting Keymap to rimz clears reload row immediately despite CORE_MEMO",
        &|screen| {
            screen.contains("✓ Keymap rimz")
                && !screen.contains("Keymap › keymap:")
                && !screen.contains("↻ reload")
        },
    );
    cmds_term.write(b"\x15?");
    let cleared_keys = wait(&cmds_term, "Keys tab clean after revert", &|screen| {
        screen.contains("[? Keys]") && screen.contains("the rimz keymap")
    });
    assert!(
        !cleared_keys.contains("↻ reload")
            && !cleared_keys.contains("this room still has the old keys"),
        "Keys tab must be clean after reverting to applied keymap:\n{cleared_keys}"
    );
    cmds_term.write(b"\x03");
    assert!(cmds_child.wait().unwrap().success());
    cmds_term.finish();
}
