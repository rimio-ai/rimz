use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use jiff::Timestamp;
use rimz::agents::{AgentState, AgentStatus, PermissionMode};
use rimz::disk::lock::WorkspaceLock;
use rimz::disk::paths::StatePaths;
use rimz::ids::{AgentKind, AgentSessionId, LaneName, PaneId, RunId, WorkflowRunId, WorkspaceId};
use rimz::pane::PaneRef;
use rimz::store::run::{RunRecord, RunStatus};
use rimz::store::snapshot::SidebarSnapshot;
use rimz::store::workflow_run::{
    self as records, AnswerLine, Bounds, DroppedStep, Ended, Ending, Hold, LogCursor, OpenStep,
    Origin, Paused, Pin, Process, Record, Settled, Starter, StepAgent, StepSeat, TimeoutAgent,
    TimeoutAgentState, TimeoutChild, TimeoutChildKind, TimeoutChildStop, TimeoutSnapshot, VERSION,
    WatchLook, Work,
};
use rimz::transcript::{TranscriptEntry, TranscriptKind};
use serde_json::json;
use tempfile::TempDir;
use unicode_width::UnicodeWidthStr;

use crate::cli::CurrentChannel;

use super::model::{BuildContext, build_run_view, build_step_view};
use super::render::{RenderOpts, render_run, render_step, width_for_tty};

fn unscoped() -> rimz::address::AddressContext {
    CurrentChannel::Unscoped.address_context()
}

fn ts(raw: &str) -> Timestamp {
    raw.parse().unwrap()
}

fn tz_plus8() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::fixed(jiff::tz::offset(8))
}

fn strip_ansi(text: &str) -> String {
    anstream::adapter::strip_str(text).to_string()
}

fn sample_run_id() -> WorkflowRunId {
    WorkflowRunId::parse("wf_0190b8172c0070008000000000000001").unwrap()
}

fn blank_answer(
    number: u64,
    block: &str,
    phase: Option<&str>,
    summary: &str,
    settled: Settled,
) -> AnswerLine {
    AnswerLine {
        number,
        parent: None,
        block: block.to_owned(),
        digest: format!("digest-{number}"),
        phase: phase.map(ToOwned::to_owned),
        summary: summary.to_owned(),
        opened: Some(ts("2026-11-30T01:33:00Z")),
        at: ts("2026-11-30T01:33:15Z"),
        input: None,
        attempts: Some(1),
        agent: None,
        seats: Vec::new(),
        board: None,
        at_timeout: None,
        last_look: None,
        dropped: Vec::new(),
        launch_refused: false,
        settled,
    }
}

fn base_record(id: WorkflowRunId, checkout: PathBuf) -> Record {
    Record {
        version: VERSION,
        id,
        origin: Origin::Name("land".to_owned()),
        checkout,
        args: None,
        engine: 1,
        bounds: Bounds {
            launches: 50,
            steps: 10_000,
            parallel: 8,
            timeout: Some("3h".to_owned()),
            expires: Some(ts("2026-11-30T04:32:55Z")),
            paused: None,
        },
        give_up: Some(ts("2026-11-30T12:09:00Z")),
        skip_capacity: false,
        launches: 3,
        files: 1,
        log: LogCursor {
            generation: 1,
            length: 0,
            lines: 0,
        },
        display_log: 0,
        journal: 0,
        covered: Some(0),
        open: BTreeMap::new(),
        owed: Vec::new(),
        ended: None,
        created_at: ts("2026-11-30T01:32:55Z"),
        starter: Starter::Hand,
        booked_tier: None,
        parent_run: None,
        depth: 0,
        report: false,
    }
}

fn setup_room() -> (TempDir, StatePaths, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    let state = StatePaths::for_project_root_under(&root, &dir.path().join("home")).unwrap();
    fs::create_dir_all(&state.root).unwrap();
    let record = rimz::workspace::record::WorkspaceRecord {
        layout: 2,
        workspace_id: state.workspace_id.clone(),
        project_root: root.clone(),
        worktree_root: None,
        session_name: "test-session".to_owned(),
        root_class: rimz::workspace::RootClass::Directory,
        rimz_bin: None,
        rimz_build: None,
        host_pid_ns: None,
        pins: Default::default(),
        remote_control_off: Default::default(),
        agent_shell: None,
        terminal_path: None,
        skipped: Vec::new(),
        updated_at: Timestamp::now(),
    };
    rimz::workspace::record::write(&state, &record).unwrap();
    (dir, state, root)
}

fn commit_fixture(
    state: &StatePaths,
    record: &mut Record,
    answers: &[AnswerLine],
    calls: &[AnswerLine],
) {
    let paths = state.workflow_run(&record.id);
    fs::create_dir_all(&paths.home).unwrap();
    let mut on_disk = record.clone();
    on_disk.log.length = 0;
    on_disk.log.lines = 0;
    on_disk.display_log = 0;
    on_disk.journal = 0;
    let guard = WorkspaceLock::acquire(&state.workspace_lock).unwrap();
    *record = records::commit(
        &paths,
        &on_disk,
        record.clone(),
        answers,
        calls,
        &[],
        &guard,
    )
    .unwrap();
}

fn assert_no_raw_json(text: &str, label: &str) {
    let plain = strip_ansi(text);
    assert!(!plain.contains('{'), "{label} emitted raw '{{':\n{plain}");
    assert!(
        !plain.contains("\"key\":"),
        "{label} emitted raw JSON key-value syntax:\n{plain}"
    );
    for needle in [
        "\"outcome\":",
        "\"readings\":",
        "\"report\":",
        "\"code\":",
        "\"stdout\":",
        "\"cause\":",
        "\"items\":",
    ] {
        assert!(
            !plain.contains(needle),
            "{label} emitted raw JSON token {needle}:\n{plain}"
        );
    }
}

#[test]
fn pipe_width_defaults_to_100_when_stdout_is_not_a_tty() {
    assert_eq!(width_for_tty(false, Some(72), None), 100);
    assert_eq!(width_for_tty(false, Some(160), None), 100);
    assert_eq!(width_for_tty(false, Some(160), Some(58)), 58);
    assert_eq!(width_for_tty(true, Some(72), Some(58)), 72);
    assert_eq!(width_for_tty(true, None, Some(58)), 100);
}

#[test]
fn workflow_stdout_width_reads_columns_env_without_tty() {
    const REEXEC_ENV: &str = "RIMZ_TEST_WORKFLOW_STDOUT_WIDTH_ENV";
    const TEST_NAME: &str =
        "cli::workflow_view::tests::workflow_stdout_width_reads_columns_env_without_tty";

    if let Some(expected) = std::env::var_os(REEXEC_ENV) {
        let expected: usize = expected.to_str().unwrap().parse().unwrap();
        assert_eq!(super::render::stdout_width(), expected);
        return;
    }

    for (columns, expected) in [(Some("58"), "58"), (Some("0"), "100"), (None, "100")] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(REEXEC_ENV, expected)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        match columns {
            Some(value) => {
                command.env("COLUMNS", value);
            }
            None => {
                command.env_remove("COLUMNS");
            }
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "COLUMNS={columns:?} expected {expected}: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn human_views_never_emit_raw_json_for_any_block_shape() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let log_path = state.workflow_run(&id).home.join("steps/1/output.log");
    fs::create_dir_all(log_path.parent().unwrap()).unwrap();

    let complex_json = json!({
        "outcome": "ok",
        "reason": "structured check",
        "empty_obj": {},
        "empty_arr": [],
        "nothing": null,
        "count": 2,
        "flag": false,
        "tags": ["alpha", "beta", "gamma"],
        "nested": { "key": "val", "deep": { "x": 1 } },
        "items": [
            { "name": "first", "ok": true },
            { "name": "second", "ok": false }
        ]
    });
    fs::write(&log_path, format!("{complex_json}\n")).unwrap();
    let plain_log = state.workflow_run(&id).home.join("steps/2/output.log");
    fs::create_dir_all(plain_log.parent().unwrap()).unwrap();
    fs::write(&plain_log, "line one\nline two\nline three\n").unwrap();

    let mut shell_json = blank_answer(
        1,
        "shell",
        Some("plan"),
        "check.py",
        Settled::Result(json!({
            "code": 0,
            "stdout": format!("{complex_json}\n"),
            "output": log_path.display().to_string(),
        })),
    );
    shell_json.input = Some(json!({
        "command": "check.py",
        "label": "check",
        "input": { "key": "val", "nested": { "a": 1 } }
    }));

    let mut shell_plain = blank_answer(
        2,
        "shell",
        Some("plan"),
        "echo hi",
        Settled::Result(json!({
            "code": 0,
            "stdout": "line one\nline two\nline three\n",
            "output": plain_log.display().to_string(),
        })),
    );
    shell_plain.input = Some(json!({ "command": "echo hi" }));

    let mut agent_md = blank_answer(
        3,
        "agent",
        Some("work"),
        "sweeper",
        Settled::Result(json!({
            "report": "## Heading\n\n**Bold** text with `code` and [link](https://example.com).\n\n---\n\n- bullet",
            "handle": "@ample-beam",
        })),
    );
    agent_md.agent = Some(StepAgent {
        handle: Some("@ample-beam".into()),
        provider: "claude".into(),
        session: None,
        run: None,
        transcript: None,
    });
    agent_md.input = Some(json!({ "profile": "sweeper", "prompt": "Do the work." }));

    let mut agent_schema = blank_answer(
        4,
        "agent",
        Some("work"),
        "classifier",
        Settled::Result(json!({ "outcome": "again", "details": { "key": "v" }, "nothing": null })),
    );
    agent_schema.input = Some(json!({
        "profile": "classifier",
        "schema": "object",
        "prompt": "Classify."
    }));

    let team_md = blank_answer(
        5,
        "team",
        Some("work"),
        "spot",
        Settled::Result(json!({ "report": "All **tests** passed." })),
    );

    let watch_ok = blank_answer(
        6,
        "watch",
        Some("watch"),
        "ci=passed",
        Settled::Result(json!({ "readings": { "ci": "passed", "pr": null } })),
    );

    let sched_ok = blank_answer(
        7,
        "schedule",
        Some("after"),
        "nightly-check",
        Settled::Result(json!({ "id": "bk_1", "next": null, "tags": ["a", "b"] })),
    );

    let now_ok = blank_answer(
        8,
        "now",
        Some("after"),
        "",
        Settled::Result(json!(1796013203593_u64)),
    );

    let mut call_ok = blank_answer(
        9,
        "workflow",
        Some("review"),
        "review-change",
        Settled::Result(
            json!({ "verdict": "approve", "notes": [{ "key": "flag" }], "meta": null }),
        ),
    );
    call_ok.input = Some(json!({ "workflow": "review-change", "args": { "base": "origin/main" } }));

    let mut record = base_record(id, root);
    record.ended = Some(Ended {
        ending: Ending::Done {
            result: json!({
                "pr": "merged",
                "details": { "key": "clean", "nothing": null },
                "items": [{ "name": "a" }]
            }),
        },
        at: ts("2026-11-30T02:27:55Z"),
        open: Vec::new(),
    });

    let answers = vec![
        shell_json,
        shell_plain,
        agent_md,
        agent_schema,
        team_md,
        watch_ok,
        sched_ok,
        now_ok,
    ];
    let calls = vec![call_ok];
    commit_fixture(&state, &mut record, &answers, &calls);

    let now = ts("2026-11-30T02:30:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let opts = RenderOpts {
        width: 100,
        tz: tz_plus8(),
        now,
        full: true,
    };

    let run_view = build_run_view(&ctx).unwrap();
    let mut run_buf = Vec::new();
    render_run(&mut run_buf, &run_view, &opts).unwrap();
    let run_out = String::from_utf8(run_buf).unwrap();
    assert_no_raw_json(&run_out, "run view");
    assert!(
        strip_ansi(&run_out).contains("returned"),
        "run view should render ending:\n{run_out}"
    );

    for step_num in 1..=9 {
        let step_view = build_step_view(&ctx, step_num).unwrap();
        let mut step_buf = Vec::new();
        render_step(&mut step_buf, &step_view, &opts).unwrap();
        let step_out = String::from_utf8(step_buf).unwrap();
        assert_no_raw_json(&step_out, &format!("step {step_num} view"));
    }
}

#[test]
fn run_view_grid_holds_at_100_72_and_48_columns_with_color_off() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    let mut s1 = blank_answer(
        1,
        "shell",
        Some("send"),
        "uv run --script \"$RIMZ_WORKFLOW_FILES\"/checks/team.py close",
        Settled::Result(json!({
            "code": 0,
            "stdout": "{\"outcome\":\"closed\",\"reason\":\"stopped recon#workflow-agents\"}\n",
            "output": "/tmp/out1.log",
        })),
    );
    s1.opened = Some(ts("2026-11-30T01:32:55Z"));
    s1.at = ts("2026-11-30T01:33:10Z");

    let mut s3 = blank_answer(
        3,
        "agent",
        Some("sweep"),
        "sweeper",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 3,
            "handle": "@bold-pillar",
            "reason": "the call ran past its timeout of 3h",
        })),
    );
    s3.opened = Some(ts("2026-11-30T01:33:15Z"));
    s3.at = ts("2026-11-30T04:33:15Z");
    s3.agent = Some(StepAgent {
        handle: Some("@bold-pillar".into()),
        provider: "antigravity".into(),
        session: Some("c73ae6ac-5809-47e4-ba2f-819e2806f336".into()),
        run: Some("run_01a22a15bbab72f3af454a432eaf9c13".into()),
        transcript: None,
    });
    s3.at_timeout = Some(TimeoutSnapshot {
        agent: TimeoutAgent {
            handle: None,
            provider: None,
            state: TimeoutAgentState::AtRest,
            since: Some(ts("2026-11-30T04:19:51Z")),
            last_activity: Some(ts("2026-11-30T04:19:51Z")),
            ask: None,
        },
        children: vec![TimeoutChild {
            handle: Some("@simple-cable".into()),
            kind: TimeoutChildKind::Subagent,
            profile: Some("gatekeeper".into()),
            provider: "codex".into(),
            session: Some("01a22aae-32d1-7a03-8e66-cbaa32d90bd7".into()),
            run: None,
            transcript: None,
            started: Some(ts("2026-11-30T04:19:46Z")),
            state: TimeoutAgentState::MidTurn,
            last_activity: Some(ts("2026-11-30T04:31:24Z")),
            task: Some("Run the full gate on HEAD.".into()),
            stop: TimeoutChildStop::WithParent,
        }],
    });

    let mut s4_call = blank_answer(
        4,
        "workflow",
        Some("review"),
        "review-change",
        Settled::Result(json!({ "verdict": "approve", "notes": 2 })),
    );
    s4_call.opened = Some(ts("2026-11-30T02:02:00Z"));
    s4_call.at = ts("2026-11-30T02:16:00Z");

    let mut s5_nested = blank_answer(
        5,
        "shell",
        Some("review"),
        "cargo xtask check",
        Settled::Result(json!({ "code": 0, "stdout": "", "output": "/tmp/out5.log" })),
    );
    s5_nested.parent = Some(4);
    s5_nested.opened = Some(ts("2026-11-30T02:02:00Z"));
    s5_nested.at = ts("2026-11-30T02:08:00Z");

    let mut s6_now = blank_answer(
        6,
        "now",
        Some("watch"),
        "",
        Settled::Result(json!(1796013203593_u64)),
    );
    s6_now.opened = Some(ts("2026-11-30T04:33:20Z"));
    s6_now.at = ts("2026-11-30T04:33:20Z");

    let mut s7_watch = blank_answer(
        7,
        "watch",
        Some("watch"),
        "(pr=merged) || (pr=closed) || (pr=open && pr.queue=dequeued)",
        Settled::Failure(json!({
            "block": "watch",
            "cause": "timeout",
            "step": 7,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s7_watch.opened = Some(ts("2026-11-30T04:34:00Z"));
    s7_watch.at = ts("2026-11-30T05:04:00Z");
    s7_watch.last_look = Some(WatchLook {
        at: ts("2026-11-30T05:04:00Z"),
        readings: BTreeMap::from([
            ("ci".into(), Some("passed".into())),
            ("pr".into(), Some("open".into())),
            ("pr.mergeable".into(), Some("mergeable".into())),
            ("pr.queue".into(), Some("none".into())),
        ]),
    });

    let mut s8_sched = blank_answer(
        8,
        "schedule",
        Some("after"),
        "nightly-audit",
        Settled::Result(json!({ "status": "booked" })),
    );
    s8_sched.opened = Some(ts("2026-11-30T05:04:00Z"));
    s8_sched.at = ts("2026-11-30T05:04:01Z");

    // 3-digit step number (105): held team step with a long hold reason that must wrap, never cut.
    let hold_reason = "claude 5h window has 18% left, the profile needs 25% before starting";
    record.open.insert(
        105,
        OpenStep {
            number: 105,
            parent: None,
            block: "team".into(),
            object: json!({ "team": "spot" }),
            digest: "digest-105".into(),
            phase: Some("build".into()),
            summary: "spot".into(),
            opened: ts("2026-11-30T05:05:00Z"),
            attempt: 1,
            expires: None,
            paused: None,
            work: Work::Held {
                since: ts("2026-11-30T05:05:00Z"),
                hold: Hold::Room {
                    reason: hold_reason.into(),
                    kind: None,
                    key: None,
                },
            },
            last_look: None,
        },
    );

    commit_fixture(
        &state,
        &mut record,
        &[s1, s3, s5_nested, s6_now, s7_watch, s8_sched],
        &[s4_call],
    );

    let now = ts("2026-11-30T05:36:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let view = build_run_view(&ctx).unwrap();

    for width in [100_usize, 72, 48] {
        let opts = RenderOpts {
            width,
            tz: tz_plus8(),
            now,
            full: false,
        };
        let mut buf = Vec::new();
        render_run(&mut buf, &view, &opts).unwrap();
        let plain = strip_ansi(&String::from_utf8(buf).unwrap());
        let lines: Vec<&str> = plain.lines().collect();

        // Header counts failure lines (steps 3 and 7 of 8 total steps).
        assert!(
            plain.contains("2 of 8 steps failed"),
            "width={width}: missing failure count:\n{plain}"
        );

        // Phase rules span the exact width.
        let send_rule = lines.iter().find(|l| l.starts_with("── send ")).unwrap();
        assert_eq!(
            send_rule.width(),
            width,
            "width={width}: phase rule width:\n{send_rule}"
        );

        // Every block name is present, plus 3-digit step 105 and nested step 5.
        for token in [
            "shell", "agent", "workflow", "now", "watch", "schedule", "team", "105",
        ] {
            assert!(
                plain.contains(token),
                "width={width}: missing {token}:\n{plain}"
            );
        }

        // Failure reasons, hold reasons, watch readings, and timeout lines wrap and are never cut.
        let squashed = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        for word in [
            "timed out after 3h",
            "@simple-cable",
            "gatekeeper",
            "RimZ stopped",
            "ci=passed",
            "pr.mergeable=mergeable",
            "pr.queue=none",
            "before starting",
        ] {
            assert!(
                squashed.contains(word),
                "width={width}: clipped '{word}':\n{plain}"
            );
        }

        // `now` row has no result line (next non-empty line is step 7).
        let now_idx = lines.iter().position(|l| l.contains(" 6    now")).unwrap();
        assert!(
            lines[now_idx + 1].contains(" 7 ✗"),
            "width={width}: now row should have no result line:\n{plain}"
        );

        if width >= 80 {
            // Col 20 alignment across top-level, nested, 8-char block, and 3-digit number!
            let row_1 = lines.iter().find(|l| l.starts_with("    1 ✓")).unwrap();
            let row_3 = lines.iter().find(|l| l.starts_with("    3 ✗")).unwrap();
            let row_4 = lines.iter().find(|l| l.starts_with("    4 ✓")).unwrap();
            let row_5 = lines.iter().find(|l| l.starts_with("    5 ✓")).unwrap();
            let row_8 = lines.iter().find(|l| l.starts_with("    8 ✓")).unwrap();
            let row_105 = lines.iter().find(|l| l.starts_with("  105 ○")).unwrap();
            for row in [row_1, row_3, row_4, row_5, row_8] {
                assert_eq!(
                    row.width(),
                    width,
                    "width={width}: timed head line not flush right:\n{row}"
                );
            }
            // Name starts at display column 19 (0-based, i.e. 1-based col 20).
            assert!(
                row_3.starts_with("    3 ✗  agent     sweeper  @bold-pillar · Antigravity"),
                "{row_3}"
            );
            assert!(
                row_4.starts_with("    4 ✓  workflow  review-change"),
                "{row_4}"
            );
            assert!(
                row_5.starts_with("    5 ✓    shell   cargo xtask check"),
                "{row_5}"
            );
            assert!(
                row_8.starts_with("    8 ✓  schedule  nightly-audit"),
                "{row_8}"
            );
            assert!(row_105.starts_with("  105 ○  team      spot"), "{row_105}");
            // START column appears at 100.
            assert!(
                row_3.contains("09:33  3h00m"),
                "width={width}: missing START/TOOK:\n{row_3}"
            );
        } else if width >= 50 {
            // 72 cols: START dropped, provider dropped on agent row, TOOK flush right, shell cut
            // from left.
            let row_1 = lines.iter().find(|l| l.starts_with("    1 ✓")).unwrap();
            let row_3 = lines.iter().find(|l| l.starts_with("    3 ✗")).unwrap();
            assert_eq!(
                row_1.width(),
                width,
                "width={width}: row_1 not flush right:\n{row_1}"
            );
            assert_eq!(
                row_3.width(),
                width,
                "width={width}: row_3 not flush right:\n{row_3}"
            );
            assert!(
                !row_3.contains("Antigravity"),
                "width={width}: provider should drop under 80:\n{row_3}"
            );
            assert!(
                !row_3.contains("09:33"),
                "width={width}: START should drop under 80:\n{row_3}"
            );
            assert!(
                row_3.ends_with("3h00m"),
                "width={width}: TOOK flush right:\n{row_3}"
            );
            assert!(
                row_1.contains("…") && row_1.contains("team.py close"),
                "width={width}: shell should cut from left:\n{row_1}"
            );
        } else {
            // 48 cols: head line has number, glyph, block, and TOOK flush right; what ran moves
            // below.
            let row_3_idx = lines.iter().position(|l| l.starts_with("    3 ✗")).unwrap();
            assert_eq!(
                lines[row_3_idx].width(),
                width,
                "width={width}: head line flush right:\n{}",
                lines[row_3_idx]
            );
            assert!(
                !lines[row_3_idx].contains("sweeper"),
                "width={width}: what ran must move off head line:\n{}",
                lines[row_3_idx]
            );
            assert!(
                lines[row_3_idx].ends_with("3h00m"),
                "width={width}: TOOK flush right:\n{}",
                lines[row_3_idx]
            );
            assert!(
                lines[row_3_idx + 1].contains("sweeper")
                    && lines[row_3_idx + 1].contains("@bold-pillar"),
                "width={width}: what ran should be first result line:\n{plain}"
            );
        }
    }
}

#[test]
fn run_view_formats_times_in_configured_zone_and_handles_timeout_vs_gives_up() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);
    record.bounds.timeout = None;
    record.bounds.expires = Some(ts("2026-11-30T12:09:00Z"));
    let mut step = blank_answer(
        1,
        "shell",
        Some("go"),
        "echo hi",
        Settled::Result(json!({"code": 0, "stdout": "", "output": "/tmp/a"})),
    );
    step.opened = Some(ts("2026-11-30T01:33:00Z"));
    step.at = ts("2026-11-30T01:33:05Z");
    commit_fixture(&state, &mut record, &[step], &[]);

    let now = ts("2026-11-30T02:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let view = build_run_view(&ctx).unwrap();

    let render_in = |offset_hours: i8| {
        let mut buf = Vec::new();
        render_run(
            &mut buf,
            &view,
            &RenderOpts {
                width: 100,
                tz: jiff::tz::TimeZone::fixed(jiff::tz::offset(offset_hours)),
                now,
                full: false,
            },
        )
        .unwrap();
        strip_ansi(&String::from_utf8(buf).unwrap())
    };

    let plus8 = render_in(8);
    let minus5 = render_in(-5);
    assert!(plus8.contains("09:32:55 +08:00"), "{plus8}");
    assert!(plus8.contains("gives up 20:09"), "{plus8}");
    assert!(plus8.contains("09:33"), "{plus8}");
    assert!(minus5.contains("20:32:55 -05:00"), "{minus5}");
    assert!(minus5.contains("gives up Mon 07:09"), "{minus5}");
    assert!(minus5.contains("20:33"), "{minus5}");
}

#[test]
fn run_view_timeout_states_cover_all_five_variants_and_child_stopped_at_fallback() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    // Write one child supervised RunRecord with completed_at to verify stopped_at formatting,
    // and leave another child without a RunRecord to verify the fallback wording.
    let child_run_id = RunId::parse("run_0190b8172c0070008000000000000009").unwrap();
    let mut child_run = RunRecord::new(
        WorkspaceId::from_project_root(&record.checkout),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Ask,
        "Run the gate".into(),
        record.checkout.clone(),
    );
    child_run.run_id = child_run_id.clone();
    child_run.started_at = ts("2026-11-30T04:19:46Z");
    child_run.completed_at = Some(ts("2026-11-30T04:33:16Z"));
    child_run.status = RunStatus::Canceled;
    rimz::harness::run::create(&state, &child_run).unwrap();

    let make_timed_out = |number: u64, handle: Option<&str>, snapshot: TimeoutSnapshot| {
        let mut line = blank_answer(
            number,
            "agent",
            Some("sweep"),
            "sweeper",
            Settled::Failure(json!({
                "block": "agent",
                "cause": "timeout",
                "step": number,
                "handle": handle,
                "reason": "the call ran past its timeout of 3h",
            })),
        );
        line.opened = Some(ts("2026-11-30T01:33:15Z"));
        line.at = ts("2026-11-30T04:33:15Z");
        line.agent = handle.map(|h| StepAgent {
            handle: Some(h.into()),
            provider: "claude".into(),
            session: None,
            run: None,
            transcript: None,
        });
        line.at_timeout = Some(snapshot);
        line
    };

    let s1 = make_timed_out(
        1,
        Some("@bold-pillar"),
        TimeoutSnapshot {
            agent: TimeoutAgent {
                handle: None,
                provider: None,
                state: TimeoutAgentState::AtRest,
                since: Some(ts("2026-11-30T04:19:51Z")),
                last_activity: Some(ts("2026-11-30T04:19:51Z")),
                ask: None,
            },
            children: vec![TimeoutChild {
                handle: Some("@simple-cable".into()),
                kind: TimeoutChildKind::Subagent,
                profile: Some("gatekeeper".into()),
                provider: "codex".into(),
                session: None,
                run: Some(child_run_id.to_string()),
                transcript: None,
                started: Some(ts("2026-11-30T04:19:46Z")),
                state: TimeoutAgentState::MidTurn,
                last_activity: Some(ts("2026-11-30T04:31:24Z")),
                task: Some("Run the gate".into()),
                stop: TimeoutChildStop::WithParent,
            }],
        },
    );
    let s2 = make_timed_out(
        2,
        Some("@mid-agent"),
        TimeoutSnapshot {
            agent: TimeoutAgent {
                handle: None,
                provider: None,
                state: TimeoutAgentState::MidTurn,
                since: Some(ts("2026-11-30T02:20:00Z")),
                last_activity: Some(ts("2026-11-30T02:21:00Z")),
                ask: None,
            },
            children: vec![TimeoutChild {
                handle: Some("@swept-child".into()),
                kind: TimeoutChildKind::Agent,
                profile: None,
                provider: "claude".into(),
                session: None,
                run: Some("run_0190b8172c0070008000000000000099".into()),
                transcript: None,
                started: Some(ts("2026-11-30T04:10:00Z")),
                state: TimeoutAgentState::Unknown,
                last_activity: None,
                task: None,
                stop: TimeoutChildStop::WithParent,
            }],
        },
    );
    let s3 = make_timed_out(
        3,
        Some("@ask-agent"),
        TimeoutSnapshot {
            agent: TimeoutAgent {
                handle: None,
                provider: None,
                state: TimeoutAgentState::AskingUser,
                since: Some(ts("2026-11-30T03:02:00Z")),
                last_activity: Some(ts("2026-11-30T03:02:00Z")),
                ask: Some("Rebase onto 6c24db60ac or wait for #2051?".into()),
            },
            children: Vec::new(),
        },
    );
    let s4 = make_timed_out(4, None, TimeoutSnapshot::not_registered());
    let s5 = make_timed_out(
        5,
        Some("@unk-agent"),
        TimeoutSnapshot {
            agent: TimeoutAgent {
                handle: None,
                provider: None,
                state: TimeoutAgentState::Unknown,
                since: None,
                last_activity: Some(ts("2026-11-30T04:19:00Z")),
                ask: None,
            },
            children: Vec::new(),
        },
    );

    commit_fixture(&state, &mut record, &[s1, s2, s3, s4, s5], &[]);
    let now = ts("2026-11-30T05:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let view = build_run_view(&ctx).unwrap();
    let mut buf = Vec::new();
    render_run(
        &mut buf,
        &view,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let plain = strip_ansi(&String::from_utf8(buf).unwrap());
    assert!(
        plain.contains(
            "at rest since 12:19, subagent @simple-cable (gatekeeper · Codex) still running"
        ),
        "{plain}"
    );
    assert!(
        plain.contains("RimZ stopped @simple-cable 13m after it started"),
        "{plain}"
    );
    assert!(
        plain.contains("mid-turn since 10:20, last activity 10:21"),
        "{plain}"
    );
    assert!(
        plain.contains("RimZ stopped @swept-child with @mid-agent"),
        "{plain}"
    );
    assert!(
        plain.contains("asking you since 11:02: Rebase onto 6c24db60ac or wait for #2051?"),
        "{plain}"
    );
    assert!(
        plain.contains("never registered: the launch made no agent session"),
        "{plain}"
    );
    assert!(
        plain.contains("state unknown, last activity 12:19"),
        "{plain}"
    );

    // JSON carries stopped_at on step 1's child and omits it on step 2's swept child.
    let json = serde_json::to_value(&view).unwrap();
    assert!(
        json["steps"][0]["at_timeout"]["children"][0]
            .get("stopped_at")
            .is_some(),
        "{json}"
    );
    assert!(
        json["steps"][1]["at_timeout"]["children"][0]
            .get("stopped_at")
            .is_none(),
        "{json}"
    );
}

#[test]
fn step_view_renders_agent_team_shell_watch_workflow_and_open_steps_with_full_unfolding() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id.clone(), root);

    let session = "69330bc8-e9c4-4573-bb74-14bd1e9ed142";
    let transcript_file = state.root.join("fake-provider-transcript.jsonl");
    fs::write(&transcript_file, "{}\n").unwrap();

    let long_prompt = (1..=25)
        .map(|i| format!("Prompt line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let final_report = "### Done\n\nAll **checks** passed with `cargo xtask check` and [docs](https://example.com).";

    // Write RimZ transcript entries for step 1: prompt with appended loop-fire footer (dropped),
    // older 6-line assistant (folded), harness subagent report, newer 6-line assistant (NOT
    // folded!), and final report (dropped).
    let kind = AgentKind::new_unchecked("antigravity");
    let sid = AgentSessionId::from(session);
    let mut e1 = TranscriptEntry::new(
        ts("2026-11-30T01:07:09Z"),
        kind.clone(),
        sid.clone(),
        TranscriptKind::Prompt,
        format!("{long_prompt}\n\n\nRule `land` fired here. ci: passed"),
    );
    e1.name = Some("ample-beam".into());
    e1.from = Some("rimz".into());
    let mut e2 = TranscriptEntry::new(
        ts("2026-11-30T01:12:34Z"),
        kind.clone(),
        sid.clone(),
        TranscriptKind::Assistant,
        "Older line 1\n\nOlder line 2\n\nOlder line 3\n\nOlder line 4\n\nOlder line 5".into(),
    );
    e2.name = Some("ample-beam".into());
    let mut e3 = TranscriptEntry::new(
        ts("2026-11-30T01:30:00Z"),
        kind.clone(),
        sid.clone(),
        TranscriptKind::Assistant,
        "Newest line 1\n\nNewest line 2\n\nNewest line 3\n\nNewest line 4\n\nNewest line 5".into(),
    );
    e3.name = Some("ample-beam".into());
    let mut e4 = TranscriptEntry::new(
        ts("2026-11-30T01:39:55Z"),
        kind.clone(),
        sid.clone(),
        TranscriptKind::Assistant,
        final_report.into(),
    );
    e4.name = Some("ample-beam".into());
    for entry in [&e1, &e2, &e3, &e4] {
        rimz::transcript::append(&state, entry).unwrap();
    }

    let mut s1 = blank_answer(
        1,
        "agent",
        Some("sweep"),
        "sweeper",
        Settled::Result(json!({ "report": final_report, "handle": "@ample-beam" })),
    );
    s1.opened = Some(ts("2026-11-30T01:07:08Z"));
    s1.at = ts("2026-11-30T01:39:56Z");
    s1.input = Some(json!({ "profile": "sweeper", "timeout": "3h", "prompt": long_prompt }));
    s1.agent = Some(StepAgent {
        handle: Some("@ample-beam".into()),
        provider: "antigravity".into(),
        session: Some(session.into()),
        run: Some("run_01a229fdcf507516bf0a31bad1a1ed3c".into()),
        transcript: Some(transcript_file.display().to_string()),
    });

    // Step 2: failed shell with 25-line log + context.json
    let step2_dir = state.workflow_run(&id).home.join("steps/2");
    fs::create_dir_all(&step2_dir).unwrap();
    let log2 = step2_dir.join("output.log");
    let ctx2 = step2_dir.join("context.json");
    let log_content = (1..=25)
        .map(|i| {
            if i == 25 {
                "could not set branch.ghostty-escape.ship-run".to_owned()
            } else {
                format!("log line {i}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n\n";
    fs::write(&log2, log_content).unwrap();
    fs::write(&ctx2, "{}").unwrap();
    let mut s2 = blank_answer(
        2,
        "shell",
        Some("build"),
        "ship cut",
        Settled::Failure(json!({
            "block": "shell",
            "cause": "exit",
            "step": 2,
            "code": 1,
            "stdout": "",
            "output": log2.display().to_string(),
            "reason": "the command exited 1",
        })),
    );
    s2.input = Some(json!({ "command": "ship.py cut", "label": "ship cut", "timeout": "90m" }));

    // Step 3: failed team with board stage and two seats
    let mut s3 = blank_answer(
        3,
        "team",
        Some("build"),
        "spot",
        Settled::Failure(json!({
            "block": "team",
            "cause": "died",
            "step": 3,
            "handle": "@glad-hazel",
            "reason": "the team's seats ended and its board never read done",
        })),
    );
    s3.board = Some("Build".into());
    s3.agent = Some(StepAgent {
        handle: Some("@glad-hazel".into()),
        provider: "claude".into(),
        session: Some("d6eb8a35-8f9e-4ef0-abd8-c8d8106c0f2a".into()),
        run: Some("run_01a22ba1204777ecb992902843b1f853".into()),
        transcript: None,
    });
    s3.seats = vec![
        StepSeat {
            handle: Some("@glad-hazel".into()),
            name: Some("glad-hazel".into()),
            role: Some("coder".into()),
            leader: true,
            provider: "claude".into(),
            session: Some("d6eb8a35-8f9e-4ef0-abd8-c8d8106c0f2a".into()),
            run: Some("run_01a22ba1204777ecb992902843b1f853".into()),
        },
        StepSeat {
            handle: Some("@steady-quill".into()),
            name: Some("steady-quill".into()),
            role: Some("reviewer".into()),
            leader: false,
            provider: "codex".into(),
            session: Some("01a22ba3-7c1e-7d40-9a51-5be2c0d4e8f1".into()),
            run: None,
        },
    ];

    // Step 4: failed nested workflow call with a dropped child step 5
    let mut s4 = blank_answer(
        4,
        "workflow",
        Some("review"),
        "review-change",
        Settled::Failure(json!({
            "block": "workflow",
            "cause": "timeout",
            "step": 4,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s4.dropped = vec![DroppedStep {
        number: 5,
        block: "agent".into(),
        summary: "reviewer".into(),
    }];

    // Step 6: timed-out watch with last_look
    let mut s6 = blank_answer(
        6,
        "watch",
        Some("watch"),
        "ci=passed",
        Settled::Failure(json!({
            "block": "watch",
            "cause": "timeout",
            "step": 6,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s6.last_look = Some(WatchLook {
        at: ts("2026-11-30T05:04:02Z"),
        readings: BTreeMap::from([
            ("ci".into(), Some("passed".into())),
            ("pr".into(), Some("open".into())),
        ]),
    });

    // Step 7: open agent step with no live room -> state unknown
    record.open.insert(
        7,
        OpenStep {
            number: 7,
            parent: None,
            block: "agent".into(),
            object: json!({ "profile": "triager", "timeout": "7d" }),
            digest: "digest-7".into(),
            phase: Some("triage".into()),
            summary: "triager".into(),
            opened: ts("2026-11-30T05:29:06Z"),
            attempt: 1,
            expires: None,
            paused: None,
            work: Work::Launch {
                launches: vec!["run_missing".into()],
                handle: Some("@deft-vista".into()),
            },
            last_look: None,
        },
    );

    commit_fixture(&state, &mut record, &[s1, s2, s3, s4, s6], &[]);
    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };

    // Run view verifies shell last non-empty log line and open step state unknown.
    let run_view = build_run_view(&ctx).unwrap();
    let mut run_buf = Vec::new();
    render_run(
        &mut run_buf,
        &run_view,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let run_plain = strip_ansi(&String::from_utf8(run_buf).unwrap());
    assert!(
        run_plain.contains("exit 1 · could not set branch.ghostty-escape.ship-run"),
        "{run_plain}"
    );
    assert!(run_plain.contains("state unknown"), "{run_plain}");

    // Step 1 without --full: older entry folded, newest entry NOT folded, prompt folded over
    // 20->12, prompt & report excluded from human Conversation.
    let step1 = build_step_view(&ctx, 1).unwrap();
    let mut buf = Vec::new();
    render_step(
        &mut buf,
        &step1,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let s1_plain = strip_ansi(&String::from_utf8(buf).unwrap());
    assert!(
        s1_plain.contains("without the prompt and the report"),
        "{s1_plain}"
    );
    assert!(
        s1_plain.contains("`cargo xtask check`")
            && !s1_plain.contains("https://example.com")
            && !s1_plain.contains("### Done"),
        "{s1_plain}"
    );
    assert!(
        s1_plain.contains("Older line 1") && !s1_plain.contains("Older line 5"),
        "older entry should fold:\n{s1_plain}"
    );
    assert!(
        s1_plain.contains("Newest line 1") && s1_plain.contains("Newest line 5"),
        "newest entry must never fold:\n{s1_plain}"
    );
    assert!(
        s1_plain.contains("Prompt line 12")
            && !s1_plain.contains("Prompt line 13")
            && s1_plain.contains("--full shows them"),
        "prompt should fold:\n{s1_plain}"
    );
    assert!(
        s1_plain.contains("Antigravity's own record, with every tool call"),
        "{s1_plain}"
    );

    // Step 1 WITH --full: older entry and prompt both unfolded!
    let mut buf_full = Vec::new();
    render_step(
        &mut buf_full,
        &step1,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: true,
        },
    )
    .unwrap();
    let s1_full = strip_ansi(&String::from_utf8(buf_full).unwrap());
    assert!(
        s1_full.contains("Older line 5"),
        "--full should unfold older conversation entry:\n{s1_full}"
    );
    assert!(
        s1_full.contains("Prompt line 25") && !s1_full.contains("--full shows them"),
        "--full should unfold prompt:\n{s1_full}"
    );

    // Step 2: failed shell shows stdout (empty), last 20 of 26 lines, and Files (log + context).
    let step2 = build_step_view(&ctx, 2).unwrap();
    let mut buf2 = Vec::new();
    render_step(
        &mut buf2,
        &step2,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let s2_plain = strip_ansi(&String::from_utf8(buf2).unwrap());
    assert!(s2_plain.contains("stdout  (empty)"), "{s2_plain}");
    assert!(s2_plain.contains("last 20 of 26 lines"), "{s2_plain}");
    assert!(
        s2_plain.contains("could not set branch.ghostty-escape.ship-run"),
        "{s2_plain}"
    );
    assert!(
        s2_plain.contains(&log2.display().to_string())
            && s2_plain.contains(&ctx2.display().to_string()),
        "{s2_plain}"
    );

    // Step 3: team shows board Stage: Build and both Seats.
    let step3 = build_step_view(&ctx, 3).unwrap();
    let mut buf3 = Vec::new();
    render_step(
        &mut buf3,
        &step3,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let s3_plain = strip_ansi(&String::from_utf8(buf3).unwrap());
    assert!(s3_plain.contains("Stage: Build"), "{s3_plain}");
    assert!(
        s3_plain.contains("@glad-hazel") && s3_plain.contains("coder · leader · Claude"),
        "{s3_plain}"
    );
    assert!(
        s3_plain.contains("@steady-quill") && s3_plain.contains("reviewer · Codex"),
        "{s3_plain}"
    );

    // Step 4: failed nested workflow call shows dropped step 5 as `stopped with the call`.
    let step4 = build_step_view(&ctx, 4).unwrap();
    let mut buf4 = Vec::new();
    render_step(
        &mut buf4,
        &step4,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let s4_plain = strip_ansi(&String::from_utf8(buf4).unwrap());
    assert!(
        s4_plain.contains("5 ✗") && s4_plain.contains("stopped with the call"),
        "{s4_plain}"
    );

    // Step 6: timed-out watch shows last look in Why it ended.
    let step6 = build_step_view(&ctx, 6).unwrap();
    let mut buf6 = Vec::new();
    render_step(
        &mut buf6,
        &step6,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let s6_plain = strip_ansi(&String::from_utf8(buf6).unwrap());
    assert!(
        s6_plain.contains("last look  13:04:02") && s6_plain.contains("passed"),
        "{s6_plain}"
    );

    // Step 7: open step with no live room shows Now -> state unknown.
    let step7 = build_step_view(&ctx, 7).unwrap();
    let mut buf7 = Vec::new();
    render_step(
        &mut buf7,
        &step7,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let s7_plain = strip_ansi(&String::from_utf8(buf7).unwrap());
    assert!(
        s7_plain.contains("── Now ") && s7_plain.contains("state unknown"),
        "{s7_plain}"
    );

    // Out-of-range step error message.
    let err = build_step_view(&ctx, 25).unwrap_err().to_string();
    assert!(
        err.contains("has no step 25; its steps are 1 to 7"),
        "{err}"
    );
}

#[test]
fn json_views_match_contract_and_drop_answers() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id.clone(), root);
    record.ended = Some(Ended {
        ending: Ending::Done {
            result: json!({ "pr": "merged" }),
        },
        at: ts("2026-11-30T02:27:55Z"),
        open: Vec::new(),
    });

    let session_ok = "11111111-1111-4111-8111-111111111111";
    let session_fail = "22222222-2222-4222-8222-222222222222";
    let kind = AgentKind::new_unchecked("claude");
    for (sid, text) in [
        (session_ok, "Succeeded reply"),
        (session_fail, "Failed reply"),
    ] {
        let mut entry = TranscriptEntry::new(
            ts("2026-11-30T01:33:10Z"),
            kind.clone(),
            AgentSessionId::from(sid),
            TranscriptKind::Assistant,
            text.into(),
        );
        entry.name = Some("worker".into());
        rimz::transcript::append(&state, &entry).unwrap();
    }

    let mut s1 = blank_answer(
        1,
        "agent",
        Some("a"),
        "worker",
        Settled::Result(json!({ "report": "Succeeded reply", "handle": "@worker" })),
    );
    s1.agent = Some(StepAgent {
        handle: Some("@worker".into()),
        provider: "claude".into(),
        session: Some(session_ok.into()),
        run: None,
        transcript: None,
    });
    let mut s2 = blank_answer(
        2,
        "agent",
        Some("b"),
        "worker",
        Settled::Failure(
            json!({ "block": "agent", "cause": "timeout", "reason": "the call ran past its timeout of 1h", "step": 2, "handle": "@worker" }),
        ),
    );
    s2.agent = Some(StepAgent {
        handle: Some("@worker".into()),
        provider: "claude".into(),
        session: Some(session_fail.into()),
        run: None,
        transcript: None,
    });

    commit_fixture(&state, &mut record, &[s1, s2], &[]);
    let now = ts("2026-11-30T03:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };

    let run_json = serde_json::to_value(build_run_view(&ctx).unwrap()).unwrap();
    assert!(
        run_json.get("answers").is_none(),
        "answers must be gone: {run_json}"
    );
    assert!(run_json.get("record").is_some());
    assert_eq!(run_json["run"]["ending"]["state"], "done");
    assert_eq!(run_json["run"]["ending"]["returned"]["pr"], "merged");
    assert_eq!(run_json["run"]["failed_steps"], json!([2]));
    assert!(run_json["steps"][0].get("settled").is_some());
    assert!(
        run_json["steps"][0].get("last_message").is_none(),
        "succeeded agent omits last_message in run view"
    );
    assert_eq!(run_json["steps"][1]["last_message"]["text"], "Failed reply");

    let step1_json = serde_json::to_value(build_step_view(&ctx, 1).unwrap()).unwrap();
    assert_eq!(
        step1_json["step"]["last_message"]["text"],
        "Succeeded reply"
    );
    assert_eq!(step1_json["conversation"]["total"], 1);
    assert_eq!(step1_json["conversation"]["shown"], 1);
    assert_eq!(step1_json["conversation"]["entries"][0]["origin"], "agent");
    assert!(step1_json.get("log").is_none());
    assert!(step1_json.get("steps").is_none());
}

#[test]
fn printed_next_commands_pass_their_own_resolvers_and_resume_gate() {
    let (_dir, state, root) = setup_room();
    let runtime = rimz::RuntimePaths::for_state(&state).unwrap();
    let store = rimz::Store::open(state.clone(), runtime).unwrap();
    let id = sample_run_id();

    // 1. Resume gate: canceled run with an owed live process (our own pid) suppresses `workflow
    //    resume`,
    // and clearing `owed` enables it.
    let mut canceled = base_record(id.clone(), root.clone());
    canceled.ended = Some(Ended {
        ending: Ending::Canceled,
        at: ts("2026-11-30T02:00:00Z"),
        open: Vec::new(),
    });
    canceled.owed = vec![records::Stop::Process {
        process: Process {
            pid: std::process::id(),
            start: None,
        },
    }];
    commit_fixture(&state, &mut canceled, &[], &[]);
    let now = ts("2026-11-30T02:05:00Z");
    let blocked_view = build_run_view(&BuildContext {
        state: &state,
        record: &canceled,
        foreign_root: None,
        reader: &unscoped(),
        now,
    })
    .unwrap();
    assert!(
        blocked_view
            .next
            .iter()
            .all(|n| !n.command.contains("workflow resume")),
        "live owed process must suppress resume command: {:?}",
        blocked_view.next
    );

    canceled.owed.clear();
    commit_fixture(&state, &mut canceled, &[], &[]);
    let resumable_view = build_run_view(&BuildContext {
        state: &state,
        record: &canceled,
        foreign_root: None,
        reader: &unscoped(),
        now,
    })
    .unwrap();
    let resume_cmd = resumable_view
        .next
        .iter()
        .find(|n| n.command.contains("workflow resume"))
        .expect("resumable canceled run must emit workflow resume");
    let _ = <crate::cli::Cli as clap::Parser>::try_parse_from(
        shlex::split(&resume_cmd.command).unwrap(),
    )
    .unwrap();

    // 2. Focus command from a named lane `#other` beside a same-named `@triager` in `#other`
    // must resolve uniquely to the step's live agent in `#triage`.
    let kind = AgentKind::new_unchecked("claude");
    let step_sid = AgentSessionId::from("aaaa1111-1111-4111-8111-111111111111");
    let other_sid = AgentSessionId::from("bbbb2222-2222-4222-8222-222222222222");
    let step_run_id = RunId::parse("run_0190b8172c0070008000000000000010").unwrap();
    let mut step_run = RunRecord::new(
        WorkspaceId::from_project_root(&root),
        kind.clone(),
        PermissionMode::Ask,
        "triage".into(),
        root.clone(),
    );
    step_run.run_id = step_run_id.clone();
    step_run.agent_name = Some("triager".into());
    step_run.agent_id = Some(step_sid.clone());
    step_run.launch_id = Some(step_sid.clone());
    step_run.workflow_step = Some(Pin {
        run: id.clone(),
        step: 1,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &step_run).unwrap();

    // Register two live agents with the same name `triager` in two different lanes with bound
    // panes.
    let mut a_step = AgentState::stub("claude", step_sid.as_str(), AgentStatus::Idle);
    a_step.name = Some("triager".into());
    a_step.launch_id = Some(step_sid.clone());
    a_step.channel = Some("triage".into());
    a_step.pane = Some(PaneRef::from_id(PaneId::parse("tmux:%1").unwrap()));
    let mut a_other = AgentState::stub("claude", other_sid.as_str(), AgentStatus::Idle);
    a_other.name = Some("triager".into());
    a_other.launch_id = Some(other_sid.clone());
    a_other.channel = Some("other".into());
    a_other.pane = Some(PaneRef::from_id(PaneId::parse("tmux:%2").unwrap()));
    let snapshot = SidebarSnapshot::build_with_agents(
        WorkspaceId::from_project_root(&root),
        vec![a_step.clone(), a_other.clone()],
        now,
    );
    let reader = CurrentChannel::Named(LaneName::dashed("other")).address_context();
    let target = rimz::address::paste_address(&a_step, &snapshot, &reader);
    let resolved = rimz::address::resolve_many(&snapshot, &target, None, &reader).unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].agent_id, step_sid);

    // Also verify `transcript` + `history` gating on a settled step with transcript vs without.
    let closed_sid = AgentSessionId::from("cccc3333-3333-4333-8333-333333333333");
    let mut entry = TranscriptEntry::new(
        ts("2026-11-30T01:35:00Z"),
        kind.clone(),
        closed_sid.clone(),
        TranscriptKind::Assistant,
        "hello".into(),
    );
    entry.channel = Some(LaneName::dashed("triage"));
    entry.name = Some("closed-agent".into());
    rimz::transcript::append(&state, &entry).unwrap();

    let mut settled_rec = base_record(id, root);
    let mut s1 = blank_answer(
        1,
        "agent",
        Some("work"),
        "sweeper",
        Settled::Result(json!({ "report": "hello", "handle": "@closed-agent" })),
    );
    s1.agent = Some(StepAgent {
        handle: Some("@closed-agent".into()),
        provider: "claude".into(),
        session: Some(closed_sid.as_str().to_owned()),
        run: None,
        transcript: Some("/nonexistent/transcript.jsonl".into()),
    });
    commit_fixture(&state, &mut settled_rec, &[s1], &[]);
    let step_view = build_step_view(
        &BuildContext {
            state: &state,
            record: &settled_rec,
            foreign_root: None,
            reader: &reader,
            now,
        },
        1,
    )
    .unwrap();
    let transcript_cmd = step_view
        .next
        .iter()
        .find(|n| n.command == format!("rimz transcript @{} --all -n 0", closed_sid))
        .unwrap_or_else(|| {
            panic!(
                "closed agent with transcript entries should emit transcript command: {:?}",
                step_view.next
            )
        });
    let _ = <crate::cli::Cli as clap::Parser>::try_parse_from(
        shlex::split(&transcript_cmd.command).unwrap(),
    )
    .unwrap();
    assert!(
        step_view
            .next
            .iter()
            .all(|n| !n.command.contains("agents history")),
        "missing transcript file / audit row must suppress agents history command: {:?}",
        step_view.next
    );

    // 3. Legacy settled step with `agent: None` falls back to its pinned `RunRecord` (ignoring
    // provisional sessions).
    let legacy_sid = AgentSessionId::from("dddd4444-4444-4444-8444-444444444444");
    let legacy_run_id = RunId::parse("run_0190b8172c0070008000000000000011").unwrap();
    let mut legacy_run = RunRecord::new(
        WorkspaceId::from_project_root(&settled_rec.checkout),
        kind.clone(),
        PermissionMode::Ask,
        "legacy".into(),
        settled_rec.checkout.clone(),
    );
    legacy_run.run_id = legacy_run_id.clone();
    legacy_run.agent_name = Some("legacy-agent".into());
    legacy_run.agent_id = Some(legacy_sid.clone());
    legacy_run.workflow_step = Some(Pin {
        run: settled_rec.id.clone(),
        step: 2,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &legacy_run).unwrap();
    let mut s2_legacy = blank_answer(
        2,
        "agent",
        Some("work"),
        "sweeper",
        Settled::Failure(
            json!({ "block": "agent", "cause": "timeout", "reason": "timed out", "step": 2, "handle": "@legacy-agent" }),
        ),
    );
    s2_legacy.opened = None;
    s2_legacy.attempts = None;
    commit_fixture(&state, &mut settled_rec, &[s2_legacy], &[]);
    let legacy_step = build_step_view(
        &BuildContext {
            state: &state,
            record: &settled_rec,
            foreign_root: None,
            reader: &reader,
            now,
        },
        2,
    )
    .unwrap();
    let recovered = legacy_step
        .step
        .agent
        .as_ref()
        .expect("legacy step recovers agent from pinned RunRecord");
    assert_eq!(recovered.provider, "claude");
    assert_eq!(recovered.session.as_deref(), Some(legacy_sid.as_str()));
    assert_eq!(recovered.run.as_deref(), Some(legacy_run_id.as_str()));
    drop(store);
}

#[test]
fn wrapping_never_splits_long_unbreakable_tokens_mid_word() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    let long_path = "/home/eddie/.rimz/notes/handoff/20261130/tmux-ghostty-escape-in-copy-mode-and-hidden-menu.md";
    let long_url = "https://example.com/org/repo/pull/2047/files/very-long-unbreakable-path-segment-that-exceeds-width";
    let long_anchor =
        "`crates/rimz/src/store/snapshot/view/aggregate/subagents.rs::project_sub_agent`";

    // Step 1: shell returning JSON object whose first field is a path wider than col budget,
    // followed by 4 more fields (reproducing ship plan step 1).
    let mut s1 = blank_answer(
        1,
        "shell",
        Some("plan"),
        "ship plan",
        Settled::Result(json!({
            "code": 0,
            "stdout": json!({
                "handoff": long_path,
                "outcome": "ok",
                "pieces": 2,
                "trunk": "main",
                "base": "origin/main"
            }).to_string(),
            "output": "/tmp/plan.log",
        })),
    );
    s1.input = Some(json!({ "command": "ship.py plan", "label": "ship plan" }));

    // Step 2: failed agent with long URL in reason and long path in child task.
    let mut s2 = blank_answer(
        2,
        "agent",
        Some("sweep"),
        "sweeper",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 2,
            "handle": "@bold-pillar",
            "reason": format!("timed out fetching {long_url} during sweep"),
        })),
    );
    s2.agent = Some(StepAgent {
        handle: Some("@bold-pillar".into()),
        provider: "claude".into(),
        session: None,
        run: None,
        transcript: None,
    });
    s2.at_timeout = Some(TimeoutSnapshot {
        agent: TimeoutAgent {
            handle: None,
            provider: None,
            state: TimeoutAgentState::AtRest,
            since: Some(ts("2026-11-30T04:19:51Z")),
            last_activity: Some(ts("2026-11-30T04:19:51Z")),
            ask: None,
        },
        children: vec![TimeoutChild {
            handle: Some("@simple-cable".into()),
            kind: TimeoutChildKind::Subagent,
            profile: Some("gatekeeper".into()),
            provider: "codex".into(),
            session: None,
            run: None,
            transcript: None,
            started: Some(ts("2026-11-30T04:19:46Z")),
            state: TimeoutAgentState::MidTurn,
            last_activity: Some(ts("2026-11-30T04:31:24Z")),
            task: Some(format!("Read {long_path} before running gate")),
            stop: TimeoutChildStop::WithParent,
        }],
    });

    // Step 3: succeeded agent with Markdown report containing a long path and symbol anchor.
    let mut s3 = blank_answer(
        3,
        "agent",
        Some("sweep"),
        "sweeper",
        Settled::Result(json!({
            "report": format!("Reviewed {long_path} and checked {long_anchor} on trunk."),
            "handle": "@ample-beam",
        })),
    );
    s3.input = Some(json!({ "profile": "sweeper", "prompt": "Review." }));

    commit_fixture(&state, &mut record, &[s1, s2, s3], &[]);
    let now = ts("2026-11-30T05:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };

    // Run view at 100 and 72 cols: path stays whole on one line, never cut mid-word.
    let run_view = build_run_view(&ctx).unwrap();
    for width in [100_usize, 72] {
        let mut buf = Vec::new();
        render_run(
            &mut buf,
            &run_view,
            &RenderOpts {
                width,
                tz: tz_plus8(),
                now,
                full: false,
            },
        )
        .unwrap();
        let plain = strip_ansi(&String::from_utf8(buf).unwrap());
        assert!(
            plain.lines().any(|line| line.contains(long_path)),
            "width={width}: long path was split across lines:\n{plain}"
        );
        assert!(
            plain.lines().any(|line| line.contains(long_url)),
            "width={width}: long URL in reason was split across lines:\n{plain}"
        );
        // Step 1's second compact line shows the second field instead of a split path tail.
        assert!(
            plain.contains("handoff") && plain.contains("+3 more fields"),
            "width={width}: second field should fit beside +3 more fields:\n{plain}"
        );
    }

    // Step views at 72 cols: path, URL, and anchor stay whole on single lines.
    for (step_num, needle) in [
        (1, long_path),
        (2, long_url),
        (2, long_path),
        (3, long_path),
        (3, long_anchor),
    ] {
        let step_view = build_step_view(&ctx, step_num).unwrap();
        let mut buf = Vec::new();
        render_step(
            &mut buf,
            &step_view,
            &RenderOpts {
                width: 72,
                tz: tz_plus8(),
                now,
                full: false,
            },
        )
        .unwrap();
        let plain = strip_ansi(&String::from_utf8(buf).unwrap());
        assert!(
            plain.lines().any(|line| line.contains(needle)),
            "step {step_num} at 72 cols split unbreakable token {needle}:\n{plain}"
        );
    }
}

#[test]
fn agent_and_team_what_ran_uses_profile_or_team_without_repeating_handle() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    // Step 1: legacy agent (no stored input) with summary "opus (ship-debug-ghostty-escape-1)".
    let mut s1 = blank_answer(
        1,
        "agent",
        Some("debug"),
        "opus (ship-debug-ghostty-escape-1)",
        Settled::Result(json!({ "outcome": "again" })),
    );
    s1.agent = Some(StepAgent {
        handle: Some("@ship-debug-ghostty-escape-1".into()),
        provider: "claude".into(),
        session: None,
        run: None,
        transcript: None,
    });

    // Step 2: modern agent with stored input.profile and summary carrying trailing (<name>).
    let mut s2 = blank_answer(
        2,
        "agent",
        Some("sweep"),
        "sweeper (bold-pillar)",
        Settled::Result(json!({ "report": "ok", "handle": "@bold-pillar" })),
    );
    s2.input = Some(json!({ "profile": "sweeper", "name": "bold-pillar", "prompt": "go" }));
    s2.agent = Some(StepAgent {
        handle: Some("@bold-pillar".into()),
        provider: "antigravity".into(),
        session: None,
        run: None,
        transcript: None,
    });

    // Step 3: team with stored input.team and summary carrying trailing (<name>).
    let mut s3 = blank_answer(
        3,
        "team",
        Some("build"),
        "spot (glad-hazel)",
        Settled::Result(json!({ "report": "shipped" })),
    );
    s3.input = Some(json!({ "team": "spot", "prompt": "build" }));
    s3.agent = Some(StepAgent {
        handle: Some("@glad-hazel".into()),
        provider: "claude".into(),
        session: None,
        run: None,
        transcript: None,
    });

    // Step 4: legacy team (no stored input) with summary carrying trailing (<name>).
    let mut s4 = blank_answer(
        4,
        "team",
        Some("build"),
        "forge (calm-oak)",
        Settled::Result(json!({ "report": "done" })),
    );
    s4.agent = Some(StepAgent {
        handle: Some("@calm-oak".into()),
        provider: "claude".into(),
        session: None,
        run: None,
        transcript: None,
    });

    commit_fixture(&state, &mut record, &[s1, s2, s3, s4], &[]);
    let now = ts("2026-11-30T05:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let opts = RenderOpts {
        width: 100,
        tz: tz_plus8(),
        now,
        full: false,
    };

    let run_view = build_run_view(&ctx).unwrap();
    let mut run_buf = Vec::new();
    render_run(&mut run_buf, &run_view, &opts).unwrap();
    let run_plain = strip_ansi(&String::from_utf8(run_buf).unwrap());
    for (expected, forbidden) in [
        (
            "opus  @ship-debug-ghostty-escape-1 · Claude",
            "(ship-debug-ghostty-escape-1)",
        ),
        ("sweeper  @bold-pillar · Antigravity", "(bold-pillar)"),
        ("spot  @glad-hazel · Claude", "(glad-hazel)"),
        ("forge  @calm-oak · Claude", "(calm-oak)"),
    ] {
        assert!(
            run_plain.contains(expected),
            "run view missing `{expected}`:\n{run_plain}"
        );
        assert!(
            !run_plain.contains(forbidden),
            "run view must not repeat handle `{forbidden}`:\n{run_plain}"
        );
    }

    for (step_num, expected, forbidden) in [
        (
            1,
            "✓ agent  opus  @ship-debug-ghostty-escape-1 · Claude",
            "(ship-debug-ghostty-escape-1)",
        ),
        (
            2,
            "✓ agent  sweeper  @bold-pillar · Antigravity",
            "(bold-pillar)",
        ),
        (3, "✓ team  spot  @glad-hazel · Claude", "(glad-hazel)"),
        (4, "✓ team  forge  @calm-oak · Claude", "(calm-oak)"),
    ] {
        let step_view = build_step_view(&ctx, step_num).unwrap();
        let mut step_buf = Vec::new();
        render_step(&mut step_buf, &step_view, &opts).unwrap();
        let step_plain = strip_ansi(&String::from_utf8(step_buf).unwrap());
        assert!(
            step_plain.contains(expected),
            "step {step_num} view missing `{expected}`:\n{step_plain}"
        );
        assert!(
            !step_plain.contains(forbidden),
            "step {step_num} view must not repeat handle `{forbidden}`:\n{step_plain}"
        );
    }
}

#[test]
fn focus_next_command_prefers_session_id_falls_back_to_handle_and_avoids_unneeded_quotes() {
    use rimz::agents::LaunchParams;
    use rimz::ids::Lane;
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    // 1. Minimal shell quoting: `#` mid-word stays unquoted, leading `#` and spaces get quoted.
    assert_eq!(
        super::resolve::focus_command("@triager#workflow-agents", None),
        "rimz agents focus @triager#workflow-agents"
    );
    assert_eq!(
        super::resolve::focus_command("@adcadc12-8ae4-4f7d-9c73-aac11911def8", None),
        "rimz agents focus @adcadc12-8ae4-4f7d-9c73-aac11911def8"
    );
    assert_eq!(
        super::resolve::focus_command("#leading-hash", None),
        "rimz agents focus '#leading-hash'"
    );
    let tricky = super::resolve::focus_command("a b$c", None);
    assert_eq!(
        shlex::split(&tricky).unwrap(),
        vec!["rimz", "agents", "focus", "a b$c"]
    );

    let (_dir, state, root) = setup_room();
    let runtime = rimz::RuntimePaths::for_state(&state).unwrap();
    let store = rimz::Store::open(state.clone(), runtime).unwrap();
    let id = sample_run_id();
    let now = ts("2026-11-30T06:00:00Z");
    let kind = AgentKind::new_unchecked("claude");
    let lane_wf: Lane =
        serde_json::from_value(json!({ "home": "trunk", "path": root, "name": "workflow-agents" }))
            .unwrap();
    let lane_other: Lane =
        serde_json::from_value(json!({ "home": "trunk", "path": root, "name": "other" })).unwrap();
    let reader = CurrentChannel::Named(LaneName::dashed("other")).address_context();

    let append_launch = |agent_id: &AgentSessionId,
                         launch_id: &AgentSessionId,
                         run_id: &RunId,
                         name: &str,
                         role: Option<&str>,
                         lane: &Lane,
                         pane: &str| {
        let mut env = EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "test-session",
            &kind,
            AgentLaunchPayload {
                agent_id: agent_id.clone(),
                launch_id: Some(launch_id.clone()),
                system_prompt_digest: None,
                agent_name: name.to_owned(),
                agent_name_explicit: false,
                launch: LaunchParams {
                    role: role.map(str::to_owned),
                    lane: Some(lane.clone()),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: Some(run_id.clone()),
                pane_id: Some(PaneId::parse(pane).unwrap()),
                runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    agent_id.as_str(),
                    std::process::id(),
                    None,
                )),
                worktree_path: Some(root.display().to_string()),
                worktree_branch: None,
                prompt: Some("triage".into()),
                description: None,
            },
        );
        env.timestamp = now;
        store.append_event(&env).unwrap();
    };

    // Case A: real session id -> prints `@<session-id>` even when another `@triager` sits in
    // `#other`.
    let real_sid = AgentSessionId::from("adcadc12-8ae4-4f7d-9c73-aac11911def8");
    let real_run_id = RunId::parse("run_0190b8172c0070008000000000000021").unwrap();
    let mut real_run = RunRecord::new(
        state.workspace_id.clone(),
        kind.clone(),
        PermissionMode::Ask,
        "triage".into(),
        root.clone(),
    );
    real_run.run_id = real_run_id.clone();
    real_run.agent_name = Some("deft-vista".into());
    real_run.agent_id = Some(real_sid.clone());
    real_run.launch_id = Some(real_sid.clone());
    real_run.workflow_step = Some(Pin {
        run: id.clone(),
        step: 1,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &real_run).unwrap();
    append_launch(
        &real_sid,
        &real_sid,
        &real_run_id,
        "deft-vista",
        Some("triager"),
        &lane_wf,
        "tmux:%1",
    );

    // Same-role distractor in `#other` (also named `shared-name` for Case C below).
    let other_sid = AgentSessionId::from("bbbb2222-2222-4222-8222-222222222222");
    let other_run_id = RunId::parse("run_0190b8172c0070008000000000000022").unwrap();
    append_launch(
        &other_sid,
        &other_sid,
        &other_run_id,
        "shared-name",
        Some("triager"),
        &lane_other,
        "tmux:%2",
    );

    // Case B: provisional session id with unique handle `@calm-oak` -> falls back to `@calm-oak`.
    let prov_unique_sid = AgentSessionId::from("launch_prov_unique");
    let prov_unique_run_id = RunId::parse("run_0190b8172c0070008000000000000023").unwrap();
    let mut prov_unique_run = RunRecord::new(
        state.workspace_id.clone(),
        kind.clone(),
        PermissionMode::Ask,
        "triage".into(),
        root.clone(),
    );
    prov_unique_run.run_id = prov_unique_run_id.clone();
    prov_unique_run.agent_name = Some("calm-oak".into());
    prov_unique_run.agent_id = Some(prov_unique_sid.clone());
    prov_unique_run.launch_id = Some(prov_unique_sid.clone());
    prov_unique_run.workflow_step = Some(Pin {
        run: id.clone(),
        step: 2,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &prov_unique_run).unwrap();
    append_launch(
        &prov_unique_sid,
        &prov_unique_sid,
        &prov_unique_run_id,
        "calm-oak",
        Some("reviewer"),
        &lane_wf,
        "tmux:%3",
    );

    // Case C: provisional session id with a second `@triager` in `#workflow-agents` -> from
    // `#other`, bare `@steady-quill` misses `#other` and `paste_address` resolves to an unquoted
    // address that `resolve_agent_one` uniquely resolves.
    let prov_ambig_sid = AgentSessionId::from("launch_prov_ambig");
    let prov_ambig_run_id = RunId::parse("run_0190b8172c0070008000000000000024").unwrap();
    let mut prov_ambig_run = RunRecord::new(
        state.workspace_id.clone(),
        kind.clone(),
        PermissionMode::Ask,
        "audit".into(),
        root.clone(),
    );
    prov_ambig_run.run_id = prov_ambig_run_id.clone();
    prov_ambig_run.agent_name = Some("steady-quill".into());
    prov_ambig_run.agent_id = Some(prov_ambig_sid.clone());
    prov_ambig_run.launch_id = Some(prov_ambig_sid.clone());
    prov_ambig_run.workflow_step = Some(Pin {
        run: id.clone(),
        step: 3,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &prov_ambig_run).unwrap();
    append_launch(
        &prov_ambig_sid,
        &prov_ambig_sid,
        &prov_ambig_run_id,
        "steady-quill",
        Some("auditor"),
        &lane_wf,
        "tmux:%4",
    );

    let mut record = base_record(id, root);
    for (step_num, run_id, handle) in [
        (1_u64, &real_run_id, "@deft-vista"),
        (2, &prov_unique_run_id, "@calm-oak"),
        (3, &prov_ambig_run_id, "@steady-quill"),
    ] {
        record.open.insert(
            step_num,
            OpenStep {
                number: step_num,
                parent: None,
                block: "agent".into(),
                object: json!({ "profile": "triager" }),
                digest: format!("digest-{step_num}"),
                phase: Some("triage".into()),
                summary: "triager".into(),
                opened: ts("2026-11-30T05:29:06Z"),
                attempt: 1,
                expires: None,
                paused: None,
                work: Work::Launch {
                    launches: vec![run_id.to_string()],
                    handle: Some(handle.into()),
                },
                last_look: None,
            },
        );
    }
    commit_fixture(&state, &mut record, &[], &[]);

    let snapshot = store.snapshot_cached().unwrap();
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &reader,
        now,
    };

    // Case A: resolves `@<session-id>` through `agents focus`'s own resolver (`resolve_agent_one`).
    let view_a = build_step_view(&ctx, 1).unwrap();
    assert_eq!(
        view_a.next[0].command,
        format!("rimz agents focus @{}", real_sid.as_str())
    );
    let argv_a = shlex::split(&view_a.next[0].command).unwrap();
    let resolved_a =
        crate::cli::resolve_agent_one(&store, &snapshot, &argv_a[3], None, &reader).unwrap();
    assert_eq!(resolved_a.agent_id, real_sid);

    // Case B: provisional session falls back to `@calm-oak` when unscoped (resolving via
    // `resolve_agent_one`), and to unquoted `@reviewer#workflow-agents` from another lane.
    let unscoped_ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let view_b_unscoped = build_step_view(&unscoped_ctx, 2).unwrap();
    assert_eq!(
        view_b_unscoped.next[0].command,
        "rimz agents focus @calm-oak"
    );
    let argv_b = shlex::split(&view_b_unscoped.next[0].command).unwrap();
    let resolved_b =
        crate::cli::resolve_agent_one(&store, &snapshot, &argv_b[3], None, &unscoped()).unwrap();
    assert_eq!(resolved_b.agent_id, prov_unique_sid);

    let view_b_other = build_step_view(&ctx, 2).unwrap();
    assert_eq!(
        view_b_other.next[0].command,
        "rimz agents focus @reviewer#workflow-agents"
    );
    let argv_b_other = shlex::split(&view_b_other.next[0].command).unwrap();
    let resolved_b_other =
        crate::cli::resolve_agent_one(&store, &snapshot, &argv_b_other[3], None, &reader).unwrap();
    assert_eq!(resolved_b_other.agent_id, prov_unique_sid);

    // Case C: provisional session + cross-lane name falls back to unquoted
    // `@auditor#workflow-agents`.
    let view_c = build_step_view(&ctx, 3).unwrap();
    assert_eq!(
        view_c.next[0].command,
        "rimz agents focus @auditor#workflow-agents"
    );
    let argv_c = shlex::split(&view_c.next[0].command).unwrap();
    let resolved_c =
        crate::cli::resolve_agent_one(&store, &snapshot, &argv_c[3], None, &reader).unwrap();
    assert_eq!(resolved_c.agent_id, prov_ambig_sid);
}

#[test]
fn input_section_keeps_fields_in_stored_order() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    // Step 1: agent with description, profile, prompt, stay, timeout -> stored order kept.
    let mut s1 = blank_answer(
        1,
        "agent",
        Some("triage"),
        "triager",
        Settled::Result(json!({ "report": "ok", "handle": "@deft-vista" })),
    );
    s1.input = Some(json!({
        "description": "Triage team notes",
        "profile": "triager",
        "prompt": "Rule on open items.",
        "stay": false,
        "timeout": "7d",
    }));

    // Step 2: shell with command, input, label, timeout -> stored order kept (command first).
    let mut s2 = blank_answer(
        2,
        "shell",
        Some("build"),
        "ship cut",
        Settled::Result(json!({ "code": 0, "stdout": "", "output": "/tmp/cut.log" })),
    );
    s2.input = Some(json!({
        "command": "uv run --quiet --script ship.py cut",
        "input": { "branch": "ghostty-escape" },
        "label": "ship cut",
        "timeout": "90m",
    }));

    // Step 3: watch with cwd, timeout, when, worktree -> stored order kept (when before worktree).
    let mut s3 = blank_answer(
        3,
        "watch",
        Some("watch"),
        "ci=passed",
        Settled::Result(json!({ "readings": { "ci": "passed" } })),
    );
    s3.input = Some(json!({
        "cwd": "/tmp/repo",
        "timeout": "30m",
        "when": "pr=merged && ci=passed",
        "worktree": "demo",
    }));

    commit_fixture(&state, &mut record, &[s1, s2, s3], &[]);
    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let opts = RenderOpts {
        width: 100,
        tz: tz_plus8(),
        now,
        full: false,
    };

    let render_input_section = |step_num: u64| {
        let view = build_step_view(&ctx, step_num).unwrap();
        let mut buf = Vec::new();
        render_step(&mut buf, &view, &opts).unwrap();
        let plain = strip_ansi(&String::from_utf8(buf).unwrap());
        let start = plain.find("── Input ").expect("Input section");
        plain[start..].to_owned()
    };

    let in1 = render_input_section(1);
    let p_desc = in1.find("description").unwrap();
    let p_prof = in1.find("profile").unwrap();
    let p_prompt = in1.find("prompt").unwrap();
    let p_stay = in1.find("stay").unwrap();
    let p_to = in1.find("timeout").unwrap();
    assert!(
        p_desc < p_prof && p_prof < p_prompt && p_prompt < p_stay && p_stay < p_to,
        "agent Input must keep fields in stored order:\n{in1}"
    );

    let in2 = render_input_section(2);
    let p_cmd = in2.find("  command").unwrap();
    let p_input = in2.find("  input").unwrap();
    let p_label = in2.find("  label").unwrap();
    let p_to2 = in2.find("  timeout").unwrap();
    assert!(
        p_cmd < p_input && p_input < p_label && p_label < p_to2,
        "shell Input must keep fields in stored order:\n{in2}"
    );

    let in3 = render_input_section(3);
    let p_cwd = in3.find("  cwd").unwrap();
    let p_to3 = in3.find("  timeout").unwrap();
    let p_when = in3.find("  when").unwrap();
    let p_wt = in3.find("  worktree").unwrap();
    assert!(
        p_cwd < p_to3 && p_to3 < p_when && p_when < p_wt,
        "watch Input must keep fields in stored order:\n{in3}"
    );
}

struct RenderedFixtureScreens {
    run_100: String,
    run_72: String,
    run_48: String,
    run_json: String,
    steps: Vec<(String, String)>,
}

fn render_new_facts_fixture_screens() -> RenderedFixtureScreens {
    use rimz::agents::{AgentLifecycleObservation, AskKind, LaunchParams, LifecycleSignal};
    use rimz::ids::{AskId, Lane};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let (_dir, state, root) = setup_room();
    let runtime = rimz::RuntimePaths::for_state(&state).unwrap();
    let store = rimz::Store::open(state.clone(), runtime).unwrap();
    let id = sample_run_id();
    let mut record = base_record(id.clone(), root.clone());
    record.origin = Origin::Name("ship".to_owned());
    record.bounds.launches = 20;
    record.launches = 6;
    record.bounds.timeout = Some("12h".to_owned());
    record.give_up = Some(ts("2026-11-30T12:09:00Z"));
    let now = ts("2026-11-30T06:00:00Z");

    let append_at = |mut env: EventEnvelope, at: Timestamp| {
        env.timestamp = at;
        store.append_event(&env).unwrap();
    };

    // Child supervised RunRecord for step 1's stopped mid-turn subagent.
    let child_run_id = RunId::parse("run_0190b8172c0070008000000000000101").unwrap();
    let mut child_run = RunRecord::new(
        state.workspace_id.clone(),
        AgentKind::new_unchecked("codex"),
        PermissionMode::Auto,
        "Run the full gate on HEAD (f6e7ed57e0).".into(),
        root.clone(),
    );
    child_run.run_id = child_run_id.clone();
    child_run.started_at = ts("2026-11-30T04:19:46Z");
    child_run.completed_at = Some(ts("2026-11-30T04:33:16Z"));
    child_run.status = RunStatus::Canceled;
    rimz::harness::run::create(&state, &child_run).unwrap();

    // RimZ transcript for step 1 (timed-out agent) and step 10 (team leader).
    let s1_sid = "c73ae6ac-5809-47e4-ba2f-819e2806f336";
    let s1_kind = AgentKind::new_unchecked("antigravity");
    let mut e1 = TranscriptEntry::new(
        ts("2026-11-30T01:33:20Z"),
        s1_kind.clone(),
        AgentSessionId::from(s1_sid),
        TranscriptKind::Prompt,
        "Get PR #2046 ready to merge.".into(),
    );
    e1.name = Some("bold-pillar".into());
    e1.from = Some("rimz".into());
    let mut e2 = TranscriptEntry::new(
        ts("2026-11-30T04:19:51Z"),
        s1_kind.clone(),
        AgentSessionId::from(s1_sid),
        TranscriptKind::Assistant,
        "Rebased cleanly onto `6c24db60ac`, pushed `f6e7ed57e0`, and launched `subagent(gatekeeper)` (`subagent:simple-cable`). Ending turn until the gatekeeper reports back.".into(),
    );
    e2.name = Some("bold-pillar".into());
    for entry in [&e1, &e2] {
        rimz::transcript::append(&state, entry).unwrap();
    }

    // Step 1: timed-out agent at rest with a mid-turn subagent child that RimZ stopped.
    let s1_transcript = state.root.join("antigravity-step1.jsonl");
    fs::write(&s1_transcript, "{}\n").unwrap();
    let mut s1 = blank_answer(
        1,
        "agent",
        Some("sweep"),
        "sweeper (bold-pillar)",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 1,
            "handle": "@bold-pillar",
            "reason": "the call ran past its timeout of 3h",
        })),
    );
    s1.opened = Some(ts("2026-11-30T01:33:15Z"));
    s1.at = ts("2026-11-30T04:33:15Z");
    s1.attempts = Some(1);
    s1.input = Some(json!({
        "description": "Prepare PR for merge",
        "profile": "sweeper",
        "prompt": "Get PR #2046 ready to merge.",
        "stay": false,
        "timeout": "3h",
    }));
    s1.agent = Some(StepAgent {
        handle: Some("@bold-pillar".into()),
        provider: "antigravity".into(),
        session: Some(s1_sid.into()),
        run: Some("run_01a22a15bbab72f3af454a432eaf9c13".into()),
        transcript: Some(s1_transcript.display().to_string()),
    });
    s1.at_timeout = Some(TimeoutSnapshot {
        agent: TimeoutAgent {
            handle: None,
            provider: None,
            state: TimeoutAgentState::AtRest,
            since: Some(ts("2026-11-30T04:19:51Z")),
            last_activity: Some(ts("2026-11-30T04:19:51Z")),
            ask: None,
        },
        children: vec![TimeoutChild {
            handle: Some("@simple-cable".into()),
            kind: TimeoutChildKind::Subagent,
            profile: Some("gatekeeper".into()),
            provider: "codex".into(),
            session: Some("01a22aae-32d1-7a03-8e66-cbaa32d90bd7".into()),
            run: Some(child_run_id.to_string()),
            transcript: Some("/tmp/codex-child.jsonl".into()),
            started: Some(ts("2026-11-30T04:19:46Z")),
            state: TimeoutAgentState::MidTurn,
            last_activity: Some(ts("2026-11-30T04:31:24Z")),
            task: Some("Run the full gate on HEAD (f6e7ed57e0).".into()),
            stop: TimeoutChildStop::WithParent,
        }],
    });

    // Step 2: timed-out asking agent.
    let mut s2 = blank_answer(
        2,
        "agent",
        Some("sweep"),
        "reviewer",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 2,
            "handle": "@calm-oak",
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s2.opened = Some(ts("2026-11-30T02:32:00Z"));
    s2.at = ts("2026-11-30T03:02:00Z");
    s2.attempts = Some(2);
    s2.input = Some(json!({
        "profile": "reviewer",
        "prompt": "Decide whether to rebase or wait.",
        "timeout": "30m",
    }));
    s2.agent = Some(StepAgent {
        handle: Some("@calm-oak".into()),
        provider: "claude".into(),
        session: Some("22222222-2222-4222-8222-222222222222".into()),
        run: Some("run_0190b8172c0070008000000000000102".into()),
        transcript: None,
    });
    s2.at_timeout = Some(TimeoutSnapshot {
        agent: TimeoutAgent {
            handle: None,
            provider: None,
            state: TimeoutAgentState::AskingUser,
            since: Some(ts("2026-11-30T02:55:00Z")),
            last_activity: Some(ts("2026-11-30T02:55:00Z")),
            ask: Some("Rebase onto 6c24db60ac or wait for #2051?".into()),
        },
        children: Vec::new(),
    });

    // Step 3: never-registered timed-out agent.
    let mut s3 = blank_answer(
        3,
        "agent",
        Some("sweep"),
        "sweeper",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 3,
            "reason": "the call ran past its timeout of 15m",
        })),
    );
    s3.opened = Some(ts("2026-11-30T03:05:00Z"));
    s3.at = ts("2026-11-30T03:20:00Z");
    s3.attempts = Some(1);
    s3.input = Some(json!({
        "profile": "sweeper",
        "prompt": "Start sweep.",
        "timeout": "15m",
    }));
    s3.at_timeout = Some(TimeoutSnapshot::not_registered());

    // Step 4: timed-out watch with last_look.
    let mut s4 = blank_answer(
        4,
        "watch",
        Some("watch"),
        "!((pr=open && ci=passed && pr.queue=none)) (timeout 30m)",
        Settled::Failure(json!({
            "block": "watch",
            "cause": "timeout",
            "step": 4,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s4.opened = Some(ts("2026-11-30T04:34:17Z"));
    s4.at = ts("2026-11-30T05:04:17Z");
    s4.attempts = None;
    s4.input = Some(json!({
        "cwd": root.display().to_string(),
        "timeout": "30m",
        "when": "!((pr=open && ci=passed && pr.queue=none) && !((pr=merged) || (pr=closed)))",
    }));
    s4.last_look = Some(WatchLook {
        at: ts("2026-11-30T05:04:02Z"),
        readings: BTreeMap::from([
            ("ci".into(), Some("passed".into())),
            ("pr".into(), Some("open".into())),
            ("pr.mergeable".into(), Some("mergeable".into())),
            ("pr.queue".into(), Some("none".into())),
        ]),
    });

    // Step 5: nested workflow call that returned (stored in display log) with two children
    // (6 and 7).
    let mut s5_call = blank_answer(
        5,
        "workflow",
        Some("review"),
        "name review-change",
        Settled::Result(json!({ "verdict": "approve", "notes": 2 })),
    );
    s5_call.opened = Some(ts("2026-11-30T02:02:11Z"));
    s5_call.at = ts("2026-11-30T02:16:40Z");
    s5_call.attempts = None;
    s5_call.input = Some(json!({
        "name": "review-change",
        "args": { "base": "origin/main" },
    }));

    let mut s6_child_shell = blank_answer(
        6,
        "shell",
        Some("review"),
        "cargo xtask check",
        Settled::Result(json!({ "code": 0, "stdout": "", "output": "/tmp/check.log" })),
    );
    s6_child_shell.parent = Some(5);
    s6_child_shell.opened = Some(ts("2026-11-30T02:02:11Z"));
    s6_child_shell.at = ts("2026-11-30T02:08:11Z");
    s6_child_shell.input = Some(json!({ "command": "cargo xtask check", "timeout": "30m" }));

    let mut s7_child_agent = blank_answer(
        7,
        "agent",
        Some("review"),
        "reviewer",
        Settled::Result(json!({
            "report": "Approve with two notes: the new flag lacks a help line, and the reference page still names the old default.",
            "handle": "@kind-binder",
        })),
    );
    s7_child_agent.parent = Some(5);
    s7_child_agent.opened = Some(ts("2026-11-30T02:08:12Z"));
    s7_child_agent.at = ts("2026-11-30T02:16:40Z");
    s7_child_agent.input = Some(json!({ "profile": "reviewer", "prompt": "Review the PR." }));
    s7_child_agent.agent = Some(StepAgent {
        handle: Some("@kind-binder".into()),
        provider: "claude".into(),
        session: Some("77777777-7777-4777-8777-777777777777".into()),
        run: Some("run_0190b8172c0070008000000000000107".into()),
        transcript: None,
    });

    // Step 8: nested workflow call that timed out dropping open step 9.
    let mut s8_call_timeout = blank_answer(
        8,
        "workflow",
        Some("verify"),
        "name deep-audit",
        Settled::Failure(json!({
            "block": "workflow",
            "cause": "timeout",
            "step": 8,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s8_call_timeout.opened = Some(ts("2026-11-30T03:25:00Z"));
    s8_call_timeout.at = ts("2026-11-30T03:55:00Z");
    s8_call_timeout.attempts = None;
    s8_call_timeout.input = Some(json!({
        "name": "deep-audit",
        "timeout": "30m",
    }));
    s8_call_timeout.dropped = vec![DroppedStep {
        number: 9,
        block: "agent".into(),
        summary: "auditor".into(),
    }];

    // Step 10: team step with two seats (one ended) and a non-Done board.
    let team_sid = "d6eb8a35-8f9e-4ef0-abd8-c8d8106c0f2a";
    let team_kind = AgentKind::new_unchecked("claude");
    let mut te1 = TranscriptEntry::new(
        ts("2026-11-30T04:45:29Z"),
        team_kind.clone(),
        AgentSessionId::from(team_sid),
        TranscriptKind::Assistant,
        "Board opened; implementing fix and waiting on reviewer.".into(),
    );
    te1.role = Some("coder".into());
    te1.name = Some("glad-hazel".into());
    let mut te2 = TranscriptEntry::new(
        ts("2026-11-30T05:02:59Z"),
        team_kind.clone(),
        AgentSessionId::from(team_sid),
        TranscriptKind::Assistant,
        "Another run already shipped the same fix; closing without a PR.".into(),
    );
    te2.role = Some("coder".into());
    te2.name = Some("glad-hazel".into());
    for entry in [&te1, &te2] {
        rimz::transcript::append(&state, entry).unwrap();
    }

    let mut s10_team = blank_answer(
        10,
        "team",
        Some("build"),
        "spot",
        Settled::Failure(json!({
            "block": "team",
            "cause": "died",
            "step": 10,
            "handle": "@glad-hazel",
            "reason": "the team's seats ended and its board never read done",
        })),
    );
    s10_team.opened = Some(ts("2026-11-30T04:45:09Z"));
    s10_team.at = ts("2026-11-30T05:09:54Z");
    s10_team.input = Some(json!({
        "description": "Build ghostty-escape",
        "prompt": "Build the narrow fix as one PR.",
        "team": "spot",
        "timeout": "3d",
        "worktree": "ghostty-escape",
    }));
    s10_team.board = Some("Build".into());
    s10_team.agent = Some(StepAgent {
        handle: Some("@glad-hazel".into()),
        provider: "claude".into(),
        session: Some(team_sid.into()),
        run: Some("run_01a22ba1204777ecb992902843b1f853".into()),
        transcript: None,
    });
    s10_team.seats = vec![
        StepSeat {
            handle: Some("@glad-hazel".into()),
            name: Some("glad-hazel".into()),
            role: Some("coder".into()),
            leader: true,
            provider: "claude".into(),
            session: Some(team_sid.into()),
            run: Some("run_01a22ba1204777ecb992902843b1f853".into()),
        },
        StepSeat {
            handle: Some("@steady-quill".into()),
            name: Some("steady-quill".into()),
            role: Some("reviewer".into()),
            leader: false,
            provider: "codex".into(),
            session: Some("01a22ba3-7c1e-7d40-9a51-5be2c0d4e8f1".into()),
            run: None,
        },
    ];

    // Step 11: schedule step.
    let mut s11_sched = blank_answer(
        11,
        "schedule",
        Some("after"),
        "nightly-audit",
        Settled::Result(
            json!({ "id": "bk_01a22c", "status": "booked", "next": "2026-12-01T00:00:00Z" }),
        ),
    );
    s11_sched.opened = Some(ts("2026-11-30T05:10:00Z"));
    s11_sched.at = ts("2026-11-30T05:10:01Z");
    s11_sched.attempts = None;
    s11_sched.input = Some(json!({
        "name": "nightly-audit",
        "trigger": "at",
        "value": "12h",
    }));

    // Step 12: live open asking agent (in record.open + live snapshot with Waiting/AwaitingInput).
    let live_sid = AgentSessionId::from("adcadc12-8ae4-4f7d-9c73-aac11911def8");
    let live_run_id = RunId::parse("run_0190b8172c0070008000000000000112").unwrap();
    let live_kind = AgentKind::new_unchecked("claude");
    let mut live_run = RunRecord::new(
        state.workspace_id.clone(),
        live_kind.clone(),
        PermissionMode::Ask,
        "Triage backlog".into(),
        root.clone(),
    );
    live_run.run_id = live_run_id.clone();
    live_run.agent_name = Some("deft-vista".into());
    live_run.agent_id = Some(live_sid.clone());
    live_run.launch_id = Some(live_sid.clone());
    live_run.workflow_step = Some(Pin {
        run: id.clone(),
        step: 12,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &live_run).unwrap();
    let lane_triage: Lane =
        serde_json::from_value(json!({ "home": "trunk", "path": root, "name": "triage" })).unwrap();
    append_at(
        EventEnvelope::agent_launched(
            state.workspace_id.clone(),
            "test-session",
            &live_kind,
            AgentLaunchPayload {
                agent_id: live_sid.clone(),
                launch_id: Some(live_sid.clone()),
                system_prompt_digest: None,
                agent_name: "deft-vista".into(),
                agent_name_explicit: false,
                launch: LaunchParams {
                    role: Some("triager".into()),
                    lane: Some(lane_triage),
                    ..Default::default()
                },
                state: AgentLaunchState::Bound,
                run_id: Some(live_run_id.clone()),
                pane_id: Some(PaneId::parse("tmux:%12").unwrap()),
                runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                    rimz::pane::RuntimeOwnerKind::Agent,
                    live_sid.as_str(),
                    std::process::id(),
                    None,
                )),
                worktree_path: Some(root.display().to_string()),
                worktree_branch: None,
                prompt: Some("Triage backlog".into()),
                description: None,
            },
        ),
        ts("2026-11-30T05:29:06Z"),
    );
    let mut live_turn = AgentLifecycleObservation::new(
        Some(live_sid.clone()),
        LifecycleSignal::TurnStarted { turn_id: None },
    );
    live_turn.launch_id = Some(live_sid.clone());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            live_kind.as_str(),
            "UserPromptSubmit",
            &live_turn,
        ),
        ts("2026-11-30T05:30:00Z"),
    );
    let mut live_ask = AgentLifecycleObservation::new(
        Some(live_sid.clone()),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: Some(AskId::new()),
            detail: Some("Merge PR #2047 now or keep it draft?".into()),
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    live_ask.launch_id = Some(live_sid.clone());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            live_kind.as_str(),
            "AskUserQuestion",
            &live_ask,
        ),
        ts("2026-11-30T05:45:00Z"),
    );
    record.open.insert(
        12,
        OpenStep {
            number: 12,
            parent: None,
            block: "agent".into(),
            object: json!({
                "description": "Triage team notes",
                "profile": "triager",
                "prompt": "Rule on open items.",
                "timeout": "7d",
            }),
            digest: "digest-12".into(),
            phase: Some("triage".into()),
            summary: "triager".into(),
            opened: ts("2026-11-30T05:29:06Z"),
            attempt: 1,
            expires: None,
            paused: None,
            work: Work::Launch {
                launches: vec![live_run_id.to_string()],
                handle: Some("@deft-vista".into()),
            },
            last_look: None,
        },
    );

    // Step 105: 3-digit step number, held step with room capacity hold reason and gives_up.
    record.open.insert(
        105,
        OpenStep {
            number: 105,
            parent: None,
            block: "team".into(),
            object: json!({
                "description": "Build tab-menu",
                "prompt": "Implement tab-menu.",
                "team": "spot",
                "timeout": "3d",
            }),
            digest: "digest-105".into(),
            phase: Some("build tab-menu".into()),
            summary: "spot".into(),
            opened: ts("2026-11-30T05:29:00Z"),
            attempt: 1,
            expires: None,
            paused: None,
            work: Work::Held {
                since: ts("2026-11-30T05:29:00Z"),
                hold: Hold::Room {
                    reason: "claude 5h window has 18% left, the profile needs 25%".into(),
                    kind: None,
                    key: None,
                },
            },
            last_look: None,
        },
    );

    commit_fixture(
        &state,
        &mut record,
        &[
            s1,
            s2,
            s3,
            s4,
            s6_child_shell,
            s7_child_agent,
            s8_call_timeout,
            s10_team,
            s11_sched,
        ],
        &[s5_call],
    );

    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let run_view = build_run_view(&ctx).unwrap();
    let render_run_w = |width: usize| {
        let mut buf = Vec::new();
        render_run(
            &mut buf,
            &run_view,
            &RenderOpts {
                width,
                tz: tz_plus8(),
                now,
                full: false,
            },
        )
        .unwrap();
        strip_ansi(&String::from_utf8(buf).unwrap())
    };
    let run_100 = render_run_w(100);
    let run_72 = render_run_w(72);
    let run_48 = render_run_w(48);
    let run_json = serde_json::to_string_pretty(&run_view).unwrap() + "\n";

    let step_specs: &[(u64, &str)] = &[
        (1, "timed-out-agent"),
        (2, "asking-agent-timeout"),
        (3, "never-registered-agent"),
        (4, "timed-out-watch"),
        (5, "nested-returned"),
        (8, "nested-timed-out"),
        (10, "team-seats-board"),
        (11, "schedule"),
        (12, "asking-agent-live"),
        (105, "held-3digit"),
    ];
    let mut steps = Vec::with_capacity(step_specs.len());
    for &(step_num, slug) in step_specs {
        let step_view = build_step_view(&ctx, step_num).unwrap();
        let mut buf = Vec::new();
        render_step(
            &mut buf,
            &step_view,
            &RenderOpts {
                width: 100,
                tz: tz_plus8(),
                now,
                full: false,
            },
        )
        .unwrap();
        let plain = strip_ansi(&String::from_utf8(buf).unwrap());
        steps.push((format!("fixture-step-{step_num}-{slug}.txt"), plain));
    }
    drop(store);
    RenderedFixtureScreens {
        run_100,
        run_72,
        run_48,
        run_json,
        steps,
    }
}

#[test]
fn new_facts_fixture_renders_every_fact_at_all_widths_and_json() {
    let screens = render_new_facts_fixture_screens();
    for (label, text) in [
        ("run-100", &screens.run_100),
        ("run-72", &screens.run_72),
        ("run-48", &screens.run_48),
    ] {
        assert_no_raw_json(text, label);
        let squashed = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            squashed.contains("6 of 12 steps failed"),
            "{label}:\n{text}"
        );
        assert!(
            squashed.contains("RimZ stopped @simple-cable 13m after it started"),
            "{label}:\n{text}"
        );
        assert!(
            squashed.contains("asking you since 10:55: Rebase onto 6c24db60ac"),
            "{label}:\n{text}"
        );
        assert!(
            squashed.contains("never registered: the launch made no agent session"),
            "{label}:\n{text}"
        );
        assert!(squashed.contains("last look 13:04"), "{label}:\n{text}");
        assert!(squashed.contains("review-change"), "{label}:\n{text}");
        assert!(squashed.contains("deep-audit"), "{label}:\n{text}");
        assert!(squashed.contains("nightly-audit"), "{label}:\n{text}");
        assert!(
            squashed.contains("waits on you · @deft-vista asks"),
            "{label}:\n{text}"
        );
        assert!(text.contains("105 ○"), "{label}:\n{text}");
        assert!(!text.contains("(bold-pillar)"), "{label}:\n{text}");
    }

    let parsed: serde_json::Value = serde_json::from_str(&screens.run_json).unwrap();
    assert!(parsed.get("answers").is_none());
    assert_eq!(parsed["steps"].as_array().unwrap().len(), 12);
    assert!(parsed["steps"][0]["at_timeout"]["children"][0]["stopped_at"].is_string());

    for (name, text) in &screens.steps {
        assert_no_raw_json(text, name);
    }
    let step12 = &screens
        .steps
        .iter()
        .find(|(name, _)| name == "fixture-step-12-asking-agent-live.txt")
        .unwrap()
        .1;
    assert!(
        step12.contains("→ rimz agents focus @adcadc12-8ae4-4f7d-9c73-aac11911def8"),
        "{step12}"
    );
    let step105 = &screens
        .steps
        .iter()
        .find(|(name, _)| name == "fixture-step-105-held-3digit.txt")
        .unwrap()
        .1;
    assert!(step105.contains("step 105 of 105"), "{step105}");
}

#[test]
fn open_step_attempts_match_generation_starts_and_none_for_non_starting_blocks() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);
    record.files = 2; // first_attempt(2) == 3

    record.open.insert(
        1,
        OpenStep {
            number: 1,
            parent: None,
            block: "watch".into(),
            object: json!({ "when": "ci=passed" }),
            digest: "d1".into(),
            phase: None,
            summary: "ci=passed".into(),
            opened: ts("2026-11-30T05:00:00Z"),
            attempt: 3,
            expires: None,
            paused: None,
            work: Work::Watch,
            last_look: None,
        },
    );
    record.open.insert(
        2,
        OpenStep {
            number: 2,
            parent: None,
            block: "agent".into(),
            object: json!({ "profile": "coder", "prompt": "p" }),
            digest: "d2".into(),
            phase: None,
            summary: "coder".into(),
            opened: ts("2026-11-30T05:01:00Z"),
            attempt: 4,
            expires: None,
            paused: None,
            work: Work::Due,
            last_look: None,
        },
    );
    commit_fixture(&state, &mut record, &[], &[]);

    let now = ts("2026-11-30T05:05:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let view = build_run_view(&ctx).unwrap();
    assert_eq!(view.steps[0].attempts, None, "watch never starts");
    assert_eq!(
        view.steps[1].attempts,
        Some(1),
        "agent started once after resume must report 1, not raw pin ordinal 4"
    );
}

#[test]
fn open_team_step_reads_asking_seat_for_live_state_and_focus_while_keeping_leader() {
    use rimz::agents::{AgentLifecycleObservation, AskKind, LaunchParams, LifecycleSignal};
    use rimz::ids::{AskId, Lane};
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let (_dir, state, root) = setup_room();
    let runtime = rimz::RuntimePaths::for_state(&state).unwrap();
    let store = rimz::Store::open(state.clone(), runtime).unwrap();
    let id = sample_run_id();
    let mut record = base_record(id.clone(), root.clone());
    let now = ts("2026-11-30T06:00:00Z");

    let append_at = |mut env: EventEnvelope, at: Timestamp| {
        env.timestamp = at;
        store.append_event(&env).unwrap();
    };

    let lead_sid = AgentSessionId::from("11111111-1111-4111-8111-111111111111");
    let rev_sid = AgentSessionId::from("22222222-2222-4222-8222-222222222222");
    let lead_run_id = RunId::parse("run_0190b8172c0070008000000000000201").unwrap();
    let mut lead_run = RunRecord::new(
        state.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Ask,
        "Build team step".into(),
        root.clone(),
    );
    lead_run.run_id = lead_run_id.clone();
    lead_run.agent_name = Some("glad-hazel".into());
    lead_run.agent_id = Some(lead_sid.clone());
    lead_run.launch_id = Some(lead_sid.clone());
    lead_run.workflow_step = Some(Pin {
        run: id.clone(),
        step: 1,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &lead_run).unwrap();

    let lane: Lane =
        serde_json::from_value(json!({ "home": "trunk", "path": root, "name": "build" })).unwrap();
    for (kind, sid, name, role, ord, pane, run_opt) in [
        (
            "claude",
            &lead_sid,
            "glad-hazel",
            "coder",
            0,
            "tmux:%21",
            Some(lead_run_id.clone()),
        ),
        (
            "codex",
            &rev_sid,
            "steady-quill",
            "reviewer",
            1,
            "tmux:%22",
            None,
        ),
    ] {
        append_at(
            EventEnvelope::agent_launched(
                state.workspace_id.clone(),
                "test-session",
                &AgentKind::new_unchecked(kind),
                AgentLaunchPayload {
                    agent_id: sid.clone(),
                    launch_id: Some(sid.clone()),
                    system_prompt_digest: None,
                    agent_name: name.into(),
                    agent_name_explicit: false,
                    launch: LaunchParams {
                        team: Some("spot".into()),
                        role: Some(role.into()),
                        lane: Some(lane.clone()),
                        launch_ordinal: Some(ord),
                        ..Default::default()
                    },
                    state: AgentLaunchState::Bound,
                    run_id: run_opt,
                    pane_id: Some(PaneId::parse(pane).unwrap()),
                    runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                        rimz::pane::RuntimeOwnerKind::Agent,
                        sid.as_str(),
                        std::process::id(),
                        None,
                    )),
                    worktree_path: Some(root.display().to_string()),
                    worktree_branch: None,
                    prompt: None,
                    description: None,
                },
            ),
            ts("2026-11-30T05:30:00Z"),
        );
    }

    // Leader finished its turn (at rest).
    let mut lead_done = AgentLifecycleObservation::new(
        Some(lead_sid.clone()),
        LifecycleSignal::TurnEnded {
            turn_id: None,
            errored: false,
            parked_on_background: false,
        },
    );
    lead_done.launch_id = Some(lead_sid.clone());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            "claude",
            "Stop",
            &lead_done,
        ),
        ts("2026-11-30T05:35:00Z"),
    );

    // Seat 2 is asking the user.
    let mut rev_ask = AgentLifecycleObservation::new(
        Some(rev_sid.clone()),
        LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind: AskKind::Question,
            ask_id: Some(AskId::new()),
            detail: Some("Approve breaking API change?".into()),
            native_key: None,
            granted_mode: None,
            permission_tool: None,
            plan_excerpt: None,
        },
    );
    rev_ask.launch_id = Some(rev_sid.clone());
    append_at(
        EventEnvelope::agent_lifecycle(
            state.workspace_id.clone(),
            "test-session".to_owned(),
            "codex",
            "AskUserQuestion",
            &rev_ask,
        ),
        ts("2026-11-30T05:45:00Z"),
    );

    let rev_launch_key = format!("seat:codex:{}", rev_sid.as_str());
    record.open.insert(
        1,
        OpenStep {
            number: 1,
            parent: None,
            block: "team".into(),
            object: json!({ "team": "spot", "prompt": "Build it" }),
            digest: "d1".into(),
            phase: Some("build".into()),
            summary: "spot".into(),
            opened: ts("2026-11-30T05:30:00Z"),
            attempt: 1,
            expires: None,
            paused: None,
            work: Work::Launch {
                launches: vec![lead_run_id.to_string(), rev_launch_key],
                handle: Some("@glad-hazel".into()),
            },
            last_look: None,
        },
    );
    commit_fixture(&state, &mut record, &[], &[]);

    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let run_view = build_run_view(&ctx).unwrap();
    let step = &run_view.steps[0];
    assert_eq!(
        step.agent.as_ref().and_then(|a| a.handle.as_deref()),
        Some("@glad-hazel"),
        "leader must stay the step's identity"
    );
    let live = step.live.as_ref().expect("live view");
    assert_eq!(live.state, TimeoutAgentState::AskingUser);
    assert!(live.asks_user);
    assert_eq!(live.ask.as_deref(), Some("Approve breaking API change?"));

    let mut run_buf = Vec::new();
    render_run(
        &mut run_buf,
        &run_view,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let run_plain = strip_ansi(&String::from_utf8(run_buf).unwrap());
    assert!(
        run_plain.contains("waits on you · @steady-quill asks"),
        "run view must name asking seat:\n{run_plain}"
    );

    let step_view = build_step_view(&ctx, 1).unwrap();
    assert!(
        step_view
            .next
            .iter()
            .any(|cmd| cmd.command.contains(&format!("@{}", rev_sid.as_str()))),
        "focus target must point to asking seat, not idle leader: {:#?}",
        step_view.next
    );
    let mut step_buf = Vec::new();
    render_step(
        &mut step_buf,
        &step_view,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let step_plain = strip_ansi(&String::from_utf8(step_buf).unwrap());
    assert!(
        step_plain.contains("@steady-quill") && step_plain.contains("Approve breaking API change?"),
        "step view Now must show asking seat and question:\n{step_plain}"
    );
    drop(store);
}

#[test]
fn new_line_without_agent_does_not_inherit_earlier_attempts_pinned_run() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id.clone(), root.clone());

    // Earlier attempt 1 left a pinned RunRecord on disk.
    let mut old_run = RunRecord::new(
        state.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "old".into(),
        root.clone(),
    );
    old_run.agent_name = Some("stale-owl".into());
    old_run.agent_id = Some(AgentSessionId::from("33333333-3333-4333-8333-333333333333"));
    old_run.workflow_step = Some(Pin {
        run: id.clone(),
        step: 1,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &old_run).unwrap();

    // New-format line (`opened: Some`) timed out never registered (`agent: None`).
    let mut new_unreg = blank_answer(
        1,
        "agent",
        None,
        "worker",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 1,
            "reason": "the call ran past its timeout of 15m",
        })),
    );
    new_unreg.opened = Some(ts("2026-11-30T04:00:00Z"));
    new_unreg.attempts = Some(2);
    new_unreg.at_timeout = Some(TimeoutSnapshot::not_registered());

    // Legacy line (`opened: None`) with known attempt 2 must not inherit attempt 1's run.
    let mut legacy_mismatched = blank_answer(
        2,
        "agent",
        None,
        "worker",
        Settled::Result(json!({ "report": "done" })),
    );
    legacy_mismatched.opened = None;
    legacy_mismatched.attempts = Some(2);
    let mut run_step2_a1 = RunRecord::new(
        state.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Auto,
        "a1".into(),
        root,
    );
    run_step2_a1.agent_name = Some("wrong-attempt".into());
    run_step2_a1.agent_id = Some(AgentSessionId::from("44444444-4444-4444-8444-444444444444"));
    run_step2_a1.workflow_step = Some(Pin {
        run: id,
        step: 2,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &run_step2_a1).unwrap();

    commit_fixture(&state, &mut record, &[new_unreg, legacy_mismatched], &[]);
    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let view = build_run_view(&ctx).unwrap();
    assert_eq!(
        view.steps[0].agent, None,
        "new line with opened: Some and agent: None must not inherit an earlier pinned run"
    );
    assert_eq!(
        view.steps[1].agent, None,
        "legacy fallback with known attempts: Some(2) must not match attempt 1's run"
    );
}

#[test]
fn step_view_resolves_ended_open_launch_cap_and_dropped_child_commands() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id.clone(), root);

    // Step 1: answered call; Step 2: launch-cap ending (`ended.open = [2]`, `step: Some(2)`).
    let s1 = blank_answer(
        1,
        "agent",
        None,
        "worker",
        Settled::Result(json!({ "report": "ok" })),
    );
    // Step 3: nested workflow call that timed out and dropped open step 4.
    let mut s3 = blank_answer(
        3,
        "workflow",
        Some("verify"),
        "name deep-audit",
        Settled::Failure(json!({
            "block": "workflow",
            "cause": "timeout",
            "step": 3,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s3.opened = Some(ts("2026-11-30T03:00:00Z"));
    s3.at = ts("2026-11-30T03:30:00Z");
    s3.dropped = vec![DroppedStep {
        number: 4,
        block: "agent".into(),
        summary: "auditor".into(),
    }];

    record.ended = Some(Ended {
        ending: Ending::Failed {
            reason: "call 2 would launch past the run's launch cap of 1".into(),
            step: Some(2),
            failure: Some(json!({
                "block": "agent",
                "cause": "launches",
                "step": 2,
                "reason": "call 2 would launch past the run's launch cap of 1",
            })),
            launch_refused: false,
        },
        at: ts("2026-11-30T04:00:00Z"),
        open: vec![2, 5],
    });
    commit_fixture(&state, &mut record, &[s1, s3], &[]);

    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let opts = RenderOpts {
        width: 100,
        tz: tz_plus8(),
        now,
        full: false,
    };

    // 1) Command printed by report_text for launch-cap ending: `rimz workflow show <id> 2`.
    let report_cmd = format!("rimz workflow show {id} 2");
    let step_num_2: u64 = report_cmd
        .split_whitespace()
        .last()
        .unwrap()
        .parse()
        .unwrap();
    let v2 = build_step_view(&ctx, step_num_2).expect("step 2 in ended.open must resolve");
    let mut buf = Vec::new();
    render_step(&mut buf, &v2, &opts).unwrap();
    let p2 = strip_ansi(&String::from_utf8(buf).unwrap());
    assert!(
        p2.contains("launch cap of 1"),
        "step 2 view must show launch-cap reason:\n{p2}"
    );

    // 2) Another step in `ended.open` (step 5): stopped with the run.
    let v5 = build_step_view(&ctx, 5).expect("step 5 in ended.open must resolve");
    let mut buf = Vec::new();
    render_step(&mut buf, &v5, &opts).unwrap();
    let p5 = strip_ansi(&String::from_utf8(buf).unwrap());
    assert!(
        p5.contains("stopped with the run"),
        "step 5 view must say stopped with the run:\n{p5}"
    );

    // 3) Dropped child step 4: follow the exact `view` command filled by `dropped_step_item`.
    let v3 = build_step_view(&ctx, 3).unwrap();
    let dropped_cmd = &v3.steps.as_ref().unwrap()[0].view;
    let step_num_4: u64 = dropped_cmd
        .split_whitespace()
        .last()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(step_num_4, 4);
    let v4 = build_step_view(&ctx, step_num_4).expect("dropped step 4 must resolve");
    let mut buf = Vec::new();
    render_step(&mut buf, &v4, &opts).unwrap();
    let p4 = strip_ansi(&String::from_utf8(buf).unwrap());
    assert!(
        p4.contains("stopped with the call") && p4.contains("auditor"),
        "dropped step 4 view must say stopped with the call:\n{p4}"
    );
}

#[test]
fn parallel_cap_hold_omits_gives_up_while_room_hold_keeps_it() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);
    record.give_up = Some(ts("2026-11-30T12:00:00Z"));
    record.open.insert(
        1,
        OpenStep {
            number: 1,
            parent: None,
            block: "agent".into(),
            object: json!({ "profile": "a", "prompt": "p" }),
            digest: "d1".into(),
            phase: None,
            summary: "a".into(),
            opened: ts("2026-11-30T05:00:00Z"),
            attempt: 0,
            expires: None,
            paused: None,
            work: Work::Held {
                since: ts("2026-11-30T05:00:00Z"),
                hold: Hold::Parallel,
            },
            last_look: None,
        },
    );
    record.open.insert(
        2,
        OpenStep {
            number: 2,
            parent: None,
            block: "agent".into(),
            object: json!({ "profile": "b", "prompt": "p" }),
            digest: "d2".into(),
            phase: None,
            summary: "b".into(),
            opened: ts("2026-11-30T05:00:00Z"),
            attempt: 0,
            expires: None,
            paused: None,
            work: Work::Held {
                since: ts("2026-11-30T05:00:00Z"),
                hold: Hold::Room {
                    reason: "claude 5h window short".into(),
                    kind: None,
                    key: None,
                },
            },
            last_look: None,
        },
    );
    commit_fixture(&state, &mut record, &[], &[]);

    let now = ts("2026-11-30T05:10:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let run_view = build_run_view(&ctx).unwrap();
    assert_eq!(
        run_view.steps[0].hold.as_ref().unwrap().gives_up,
        None,
        "Hold::Parallel must never set gives_up"
    );
    assert_eq!(
        run_view.steps[1].hold.as_ref().unwrap().gives_up,
        Some(ts("2026-11-30T12:00:00Z")),
        "Hold::Room must keep gives_up"
    );

    let step1 = build_step_view(&ctx, 1).unwrap();
    let mut buf = Vec::new();
    render_step(
        &mut buf,
        &step1,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let plain1 = strip_ansi(&String::from_utf8(buf).unwrap());
    assert!(
        !plain1.contains("gives up"),
        "parallel-cap held step must not print gives up:\n{plain1}"
    );
}

#[test]
fn settled_step_conversation_and_last_message_stay_within_step_window() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    let sid = "55555555-5555-4555-8555-555555555555";
    let kind = AgentKind::new_unchecked("claude");
    for (at, msg) in [
        (
            "2026-11-30T01:00:00Z",
            "Earlier unrelated reply before opened",
        ),
        ("2026-11-30T02:10:00Z", "Step work in progress"),
        ("2026-11-30T02:20:00Z", "Step final reply before timeout"),
        (
            "2026-11-30T04:00:00Z",
            "Post-timeout resumed user follow-up",
        ),
    ] {
        let mut entry = TranscriptEntry::new(
            ts(at),
            kind.clone(),
            AgentSessionId::from(sid),
            TranscriptKind::Assistant,
            msg.into(),
        );
        entry.name = Some("calm-oak".into());
        rimz::transcript::append(&state, &entry).unwrap();
    }

    let mut s1 = blank_answer(
        1,
        "agent",
        None,
        "worker",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 1,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s1.opened = Some(ts("2026-11-30T02:00:00Z"));
    s1.at = ts("2026-11-30T02:30:00Z");
    s1.agent = Some(StepAgent {
        handle: Some("@calm-oak".into()),
        provider: "claude".into(),
        session: Some(sid.into()),
        run: Some("run_0190b8172c0070008000000000000255".into()),
        transcript: None,
    });
    commit_fixture(&state, &mut record, &[s1], &[]);

    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let step_view = build_step_view(&ctx, 1).unwrap();
    assert_eq!(
        step_view
            .step
            .last_message
            .as_ref()
            .and_then(|opt| opt.as_ref())
            .map(|m| m.text.as_str()),
        Some("Step final reply before timeout"),
        "last_message must not include post-settled entries"
    );
    let conv = step_view.conversation.expect("conversation");
    assert_eq!(conv.total, 2, "counts must only include [opened, settled]");
    assert_eq!(conv.shown, 2);
    assert!(
        conv.entries
            .iter()
            .all(|e| !e.text.contains("Earlier unrelated") && !e.text.contains("Post-timeout")),
        "conversation entries must stay within [opened, settled]: {:#?}",
        conv.entries
    );
}

#[test]
fn workflow_call_what_ran_renders_name_path_and_script_label() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    let mut c1 = blank_answer(
        1,
        "workflow",
        None,
        "name review-change",
        Settled::Result(json!({ "ok": true })),
    );
    c1.input = Some(json!({ "name": "review-change" }));

    let mut c2 = blank_answer(
        2,
        "workflow",
        None,
        "path ./sub.js",
        Settled::Result(json!({ "ok": true })),
    );
    c2.input = Some(json!({ "path": "./sub.js" }));

    let mut c3 = blank_answer(
        3,
        "workflow",
        None,
        "script return 1",
        Settled::Result(json!(1)),
    );
    c3.input = Some(json!({ "script": "return 1" }));

    commit_fixture(&state, &mut record, &[], &[c1, c2, c3]);
    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let run_view = build_run_view(&ctx).unwrap();
    let mut buf = Vec::new();
    render_run(
        &mut buf,
        &run_view,
        &RenderOpts {
            width: 100,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let plain = strip_ansi(&String::from_utf8(buf).unwrap());
    assert!(
        plain.contains("review-change") && !plain.contains("name review-change"),
        "named workflow call must print value, not 'name <value>':\n{plain}"
    );
    assert!(
        plain.contains("./sub.js") && !plain.contains("path ./sub.js"),
        "path workflow call must print value, not 'path <value>':\n{plain}"
    );
    assert!(
        plain.contains("(script)") && !plain.contains("script return 1"),
        "inline script call must print (script):\n{plain}"
    );
}

#[test]
fn shell_log_readers_handle_invalid_utf8_and_bounded_tail() {
    let (dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    let log_path = dir.path().join("binary-tail.log");
    let mut bytes = Vec::new();
    for i in 1..=25 {
        bytes.extend_from_slice(format!("line {i}\n").as_bytes());
    }
    bytes.extend_from_slice(b"bad bytes \xff\xfe here\nfinal failure \xff line\n\n");
    fs::write(&log_path, &bytes).unwrap();

    let big_log = dir.path().join("big-tail.log");
    let mut big_bytes = vec![b'a'; 70 * 1024];
    big_bytes.extend_from_slice(b"\ntail error \xff line\r\n\n");
    fs::write(&big_log, &big_bytes).unwrap();

    let mut s1 = blank_answer(
        1,
        "shell",
        None,
        "check",
        Settled::Failure(json!({
            "block": "shell",
            "cause": "exit",
            "code": 1,
            "step": 1,
            "stdout": "",
            "output": log_path.display().to_string(),
            "reason": "the command exited 1",
        })),
    );
    s1.opened = Some(ts("2026-11-30T05:00:00Z"));
    s1.at = ts("2026-11-30T05:01:00Z");

    let mut s2 = blank_answer(
        2,
        "shell",
        None,
        "big",
        Settled::Failure(json!({
            "block": "shell",
            "cause": "exit",
            "code": 1,
            "step": 2,
            "stdout": "",
            "output": big_log.display().to_string(),
            "reason": "the command exited 1",
        })),
    );
    s2.opened = Some(ts("2026-11-30T05:01:00Z"));
    s2.at = ts("2026-11-30T05:02:00Z");

    commit_fixture(&state, &mut record, &[s1, s2], &[]);

    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let run_view = build_run_view(&ctx).unwrap();
    let last_line = run_view.steps[0]
        .shell_last_line
        .as_deref()
        .expect("non-UTF-8 log must still yield lossy last non-empty line");
    assert!(
        last_line.contains("final failure") && last_line.contains('\u{fffd}'),
        "{last_line:?}"
    );
    let big_last = run_view.steps[1]
        .shell_last_line
        .as_deref()
        .expect("large log must yield its last non-empty line");
    assert_eq!(big_last, "tail error \u{fffd} line");

    let step_view = build_step_view(&ctx, 1).unwrap();
    let log = step_view
        .log
        .expect("non-UTF-8 log must still yield lossy LogTailView");
    assert_eq!(
        log.lines, 28,
        "expected 28 lines in log (including trailing blank)"
    );
    assert_eq!(log.tail.len(), 20);
    assert!(log.tail.iter().any(|l| l.contains("bad bytes \u{fffd}")));
}

#[test]
fn rendering_edges_watch_done_cap_narrow_step_wrap_missing_handle_provider() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    // 1) Done watch step with many readings -> capped to 2 lines in run view.
    let mut s1 = blank_answer(
        1,
        "watch",
        None,
        "many-keys",
        Settled::Result(json!({
            "readings": {
                "alpha_key_one": "value_one",
                "beta_key_two": "value_two",
                "gamma_key_three": "value_three",
                "delta_key_four": "value_four",
                "epsilon_key_five": "value_five",
                "zeta_key_six": "value_six",
                "eta_key_seven": "value_seven",
                "theta_key_eight": "value_eight",
            }
        })),
    );
    s1.opened = Some(ts("2026-11-30T05:00:00Z"));
    s1.at = ts("2026-11-30T05:01:00Z");

    // 2) Agent with no handle but known provider -> provider still prints at >= 80 cols.
    let mut s2 = blank_answer(
        2,
        "agent",
        None,
        "reviewer",
        Settled::Result(json!({ "report": "ok" })),
    );
    s2.opened = Some(ts("2026-11-30T05:01:00Z"));
    s2.at = ts("2026-11-30T05:02:00Z");
    s2.input = Some(json!({ "profile": "reviewer", "prompt": "p" }));
    s2.agent = Some(StepAgent {
        handle: None,
        provider: "claude".into(),
        session: None,
        run: Some("run_0190b8172c0070008000000000000299".into()),
        transcript: None,
    });

    // 3) Timed-out agent with child for narrow step view wrapping at 48 cols.
    let mut s3 = blank_answer(
        3,
        "agent",
        Some("very-long-phase-name-for-narrow-wrapping"),
        "sweeper",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 3,
            "reason": "the call ran past its timeout of 3h",
        })),
    );
    s3.opened = Some(ts("2026-11-30T01:33:15Z"));
    s3.at = ts("2026-11-30T04:33:15Z");
    s3.input = Some(json!({ "profile": "sweeper", "prompt": "p", "timeout": "3h" }));
    s3.agent = Some(StepAgent {
        handle: Some("@bold-pillar".into()),
        provider: "antigravity".into(),
        session: None,
        run: Some("run_0190b8172c0070008000000000000298".into()),
        transcript: None,
    });
    s3.at_timeout = Some(TimeoutSnapshot {
        agent: TimeoutAgent {
            handle: None,
            provider: None,
            state: TimeoutAgentState::AtRest,
            since: Some(ts("2026-11-30T04:19:51Z")),
            last_activity: Some(ts("2026-11-30T04:19:51Z")),
            ask: None,
        },
        children: vec![TimeoutChild {
            handle: Some("@simple-cable".into()),
            kind: TimeoutChildKind::Subagent,
            profile: Some("gatekeeper".into()),
            provider: "codex".into(),
            session: None,
            run: None,
            transcript: None,
            started: Some(ts("2026-11-30T04:19:46Z")),
            state: TimeoutAgentState::MidTurn,
            last_activity: Some(ts("2026-11-30T04:31:24Z")),
            task: Some("Run the full gate on HEAD.".into()),
            stop: TimeoutChildStop::WithParent,
        }],
    });

    commit_fixture(&state, &mut record, &[s1, s2, s3], &[]);
    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };

    // Run view at 80 cols: done watch capped with `+N more` AND missing-handle step shows Claude.
    let run_view = build_run_view(&ctx).unwrap();
    let mut run_buf = Vec::new();
    render_run(
        &mut run_buf,
        &run_view,
        &RenderOpts {
            width: 80,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let run_plain = strip_ansi(&String::from_utf8(run_buf).unwrap());
    assert!(
        run_plain.contains("more line"),
        "done watch readings over 2 lines must be capped:\n{run_plain}"
    );
    let step2_line = run_plain
        .lines()
        .find(|line| line.contains("reviewer"))
        .expect("step 2 line");
    assert!(
        step2_line.contains("Claude"),
        "provider must remain when handle is missing:\n{step2_line}"
    );

    // Step view at 48 cols: title lines and timeout child lines wrap within 48 cols.
    let step3 = build_step_view(&ctx, 3).unwrap();
    let mut step_buf = Vec::new();
    render_step(
        &mut step_buf,
        &step3,
        &RenderOpts {
            width: 48,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let step_plain = strip_ansi(&String::from_utf8(step_buf).unwrap());
    for line in step_plain.lines() {
        // Ignore unwrapped run id / paths / commands (none here except run id which is 35 chars).
        assert!(
            line.width() <= 48,
            "narrow step view line exceeded 48 cols ({} cols): {line:?}\nfull:\n{step_plain}",
            line.width()
        );
    }
}

#[test]
fn team_timeout_prints_asking_seat_beside_question_and_legacy_falls_back_to_leader() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    // Step 1: team step whose leader `@glad-hazel` rested while seat `@steady-quill` asked.
    let mut s1 = blank_answer(
        1,
        "team",
        Some("ship"),
        "spot",
        Settled::Failure(json!({
            "block": "team",
            "cause": "timeout",
            "step": 1,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s1.opened = Some(ts("2026-11-30T04:00:00Z"));
    s1.at = ts("2026-11-30T04:30:00Z");
    s1.input = Some(json!({ "team": "spot", "prompt": "ship it", "timeout": "30m" }));
    s1.agent = Some(StepAgent {
        handle: Some("@glad-hazel".into()),
        provider: "claude".into(),
        session: Some("sess-lead".into()),
        run: Some("run_0190b8172c0070008000000000000301".into()),
        transcript: None,
    });
    s1.at_timeout = Some(TimeoutSnapshot {
        agent: TimeoutAgent {
            handle: Some("@steady-quill".into()),
            provider: Some("codex".into()),
            state: TimeoutAgentState::AskingUser,
            since: Some(ts("2026-11-30T04:10:00Z")),
            last_activity: Some(ts("2026-11-30T04:10:00Z")),
            ask: Some("Approve deploy?".into()),
        },
        children: Vec::new(),
    });

    // Step 2: legacy timeout record without handle/provider on `at_timeout.agent` falls back to
    // the leader.
    let mut s2 = blank_answer(
        2,
        "team",
        Some("ship"),
        "spot",
        Settled::Failure(json!({
            "block": "team",
            "cause": "timeout",
            "step": 2,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s2.opened = Some(ts("2026-11-30T04:30:00Z"));
    s2.at = ts("2026-11-30T05:00:00Z");
    s2.input = Some(json!({ "team": "spot", "prompt": "legacy", "timeout": "30m" }));
    s2.agent = Some(StepAgent {
        handle: Some("@glad-hazel".into()),
        provider: "claude".into(),
        session: None,
        run: None,
        transcript: None,
    });
    s2.at_timeout = Some(TimeoutSnapshot {
        agent: TimeoutAgent {
            handle: None,
            provider: None,
            state: TimeoutAgentState::AtRest,
            since: Some(ts("2026-11-30T04:50:00Z")),
            last_activity: Some(ts("2026-11-30T04:50:00Z")),
            ask: None,
        },
        children: Vec::new(),
    });

    commit_fixture(&state, &mut record, &[s1, s2], &[]);
    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let opts = RenderOpts {
        width: 100,
        tz: tz_plus8(),
        now,
        full: false,
    };

    // Step 1 view: Why it ended names `@steady-quill` with its question, never `@glad-hazel`.
    let v1 = build_step_view(&ctx, 1).unwrap();
    let mut buf1 = Vec::new();
    render_step(&mut buf1, &v1, &opts).unwrap();
    let plain1 = strip_ansi(&String::from_utf8(buf1).unwrap());
    let why_line = plain1
        .lines()
        .find(|line| line.contains("asking you"))
        .unwrap_or_else(|| panic!("expected asking-you line in Why it ended:\n{plain1}"));
    assert!(
        why_line.contains("@steady-quill")
            && why_line.contains("Approve deploy?")
            && !why_line.contains("@glad-hazel"),
        "Why it ended must print the asking seat beside its question:\n{why_line}\nfull:\n{plain1}"
    );
    // JSON carries both handle and provider on `at_timeout.agent`.
    let json1 = serde_json::to_value(&v1).unwrap();
    assert_eq!(
        json1["step"]["at_timeout"]["agent"]["handle"],
        "@steady-quill"
    );
    assert_eq!(json1["step"]["at_timeout"]["agent"]["provider"], "codex");

    // Run view also attributes the asking line to `@steady-quill`.
    let run_view = build_run_view(&ctx).unwrap();
    let mut run_buf = Vec::new();
    render_run(&mut run_buf, &run_view, &opts).unwrap();
    let run_plain = strip_ansi(&String::from_utf8(run_buf).unwrap());
    let run_ask = run_plain
        .lines()
        .find(|line| line.contains("asking you"))
        .unwrap_or_else(|| panic!("expected asking-you line in run view:\n{run_plain}"));
    assert!(
        run_ask.contains("@steady-quill") && run_ask.contains("Approve deploy?"),
        "run view must print the asking seat beside its question:\n{run_ask}"
    );

    // Step 2 (legacy record lacking handle/provider): falls back to leader `@glad-hazel`.
    let v2 = build_step_view(&ctx, 2).unwrap();
    let mut buf2 = Vec::new();
    render_step(&mut buf2, &v2, &opts).unwrap();
    let plain2 = strip_ansi(&String::from_utf8(buf2).unwrap());
    let rest_line = plain2
        .lines()
        .find(|line| line.contains("at rest since"))
        .unwrap_or_else(|| panic!("expected at-rest line in Why it ended:\n{plain2}"));
    assert!(
        rest_line.contains("@glad-hazel"),
        "legacy timeout record without seat handle must still render leader:\n{rest_line}"
    );
}

#[test]
fn views_succeed_with_malformed_display_log_line_beside_good_line() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id.clone(), root);
    let mut c1 = blank_answer(
        1,
        "workflow",
        None,
        "name review",
        Settled::Result(json!({ "ok": true })),
    );
    c1.input = Some(json!({ "name": "review" }));
    commit_fixture(&state, &mut record, &[], &[c1]);

    // Prepend a malformed line beside the good display row.
    let paths = state.workflow_run(&id);
    let calls_path = paths.calls(record.log.generation);
    let good = fs::read(&calls_path).unwrap();
    let mut mixed = b"{broken-json\n".to_vec();
    mixed.extend_from_slice(&good);
    fs::write(&calls_path, &mixed).unwrap();
    record.display_log = mixed.len() as u64;

    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now: ts("2026-11-30T06:00:00Z"),
    };
    let run_view = build_run_view(&ctx).expect("run view must ignore malformed display line");
    assert_eq!(run_view.steps.len(), 1);
    assert_eq!(run_view.steps[0].number, 1);
    let step_view =
        build_step_view(&ctx, 1).expect("step view must read good display row beside bad line");
    assert_eq!(step_view.step.result, Some(json!({ "ok": true })));
}

#[test]
fn read_bounded_line_and_shell_log_mark_cut_lines_with_ellipsis() {
    use std::io::BufReader;

    let read_one = |input: &[u8], cap: usize, buf_cap: usize| -> String {
        let mut reader = BufReader::with_capacity(buf_cap, input);
        let mut out = Vec::new();
        assert!(super::model::read_bounded_line(&mut reader, &mut out, cap).unwrap());
        String::from_utf8_lossy(&out).into_owned()
    };

    // Uncut lines (exact cap, LF, CRLF, and CRLF split across buffer boundary) have no marker.
    assert_eq!(read_one(b"hello\n", 5, 64), "hello");
    assert_eq!(read_one(b"hello\r\n", 5, 64), "hello");
    assert_eq!(read_one(b"hello\r\n", 5, 6), "hello");
    // Lines cut at the bound end with `…` (LF, CRLF, EOF, and lone trailing `\r` at EOF).
    assert_eq!(read_one(b"hello!\n", 5, 64), "hello…");
    assert_eq!(read_one(b"hello!\r\n", 5, 64), "hello…");
    assert_eq!(read_one(b"hello!", 5, 64), "hello…");
    assert_eq!(read_one(b"hello\r", 5, 64), "hello…");
    assert_eq!(read_one(b"hello\rx\n", 5, 6), "hello…");

    // End-to-end through `build_step_view`: a >64 KiB log line is marked cut with `…`.
    let (dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);
    let log_path = dir.path().join("long-line.log");
    let mut bytes = vec![b'x'; 70 * 1024];
    bytes.extend_from_slice(b"\nshort line\n");
    fs::write(&log_path, &bytes).unwrap();
    let s1 = blank_answer(
        1,
        "shell",
        None,
        "cmd",
        Settled::Failure(json!({
            "block": "shell",
            "cause": "exit",
            "code": 1,
            "step": 1,
            "stdout": "",
            "output": log_path.display().to_string(),
            "reason": "the command exited 1",
        })),
    );
    commit_fixture(&state, &mut record, &[s1], &[]);
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now: ts("2026-11-30T06:00:00Z"),
    };
    let step_view = build_step_view(&ctx, 1).unwrap();
    let log = step_view.log.expect("shell log tail");
    assert!(
        log.tail[0].ends_with('…'),
        "cut shell-log line must end with `…`, got tail ending {:?}",
        &log.tail[0][log.tail[0].len().saturating_sub(16)..]
    );
    assert_eq!(log.tail[1], "short line");
}

#[test]
fn synthetic_dropped_step_invents_no_phase_or_parent_and_names_closing_call() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    let mut s3 = blank_answer(
        3,
        "workflow",
        Some("verify"),
        "name deep-audit",
        Settled::Failure(json!({
            "block": "workflow",
            "cause": "timeout",
            "step": 3,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s3.opened = Some(ts("2026-11-30T03:00:00Z"));
    s3.at = ts("2026-11-30T03:30:00Z");
    s3.dropped = vec![DroppedStep {
        number: 4,
        block: "agent".into(),
        summary: "auditor".into(),
    }];
    commit_fixture(&state, &mut record, &[s3], &[]);

    let now = ts("2026-11-30T06:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let opts = RenderOpts {
        width: 100,
        tz: tz_plus8(),
        now,
        full: false,
    };

    let v4 = build_step_view(&ctx, 4).expect("dropped step 4 must resolve");
    assert_eq!(v4.step.phase, None, "must not invent closing call's phase");
    assert_eq!(
        v4.step.parent, None,
        "must not invent closing call as parent"
    );
    assert_eq!(v4.next[0].reads, "the workflow call that stopped this step");
    let mut buf4 = Vec::new();
    render_step(&mut buf4, &v4, &opts).unwrap();
    let p4 = strip_ansi(&String::from_utf8(buf4).unwrap());
    assert!(
        !p4.contains("verify"),
        "dropped step view must not print closing call's phase:\n{p4}"
    );
    assert!(
        p4.contains("stopped with the call (step 3)"),
        "dropped step view must name step 3 as what stopped it:\n{p4}"
    );

    // Closing call's own Steps section must also not invent a parent or indent as a grandchild.
    let v3 = build_step_view(&ctx, 3).unwrap();
    let dropped_row = &v3.steps.as_ref().unwrap()[0];
    assert_eq!(dropped_row.parent, None);
    assert_eq!(dropped_row.phase, None);
    let mut buf3 = Vec::new();
    render_step(&mut buf3, &v3, &opts).unwrap();
    let p3 = strip_ansi(&String::from_utf8(buf3).unwrap());
    assert!(
        p3.contains("    4 ✗  agent     auditor"),
        "dropped step in Steps section must not be indented as grandchild:\n{p3}"
    );
}

#[test]
fn sleep_block_renders_like_watch_in_run_view_step_view_and_json() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    // Step 1: settled done sleep (`null` result, no attempts).
    let mut s1 = blank_answer(
        1,
        "sleep",
        Some("wait"),
        "15m",
        Settled::Result(serde_json::Value::Null),
    );
    s1.opened = Some(ts("2026-11-30T01:33:00Z"));
    s1.at = ts("2026-11-30T01:48:00Z");
    s1.attempts = None;
    s1.input = Some(json!({ "for": "15m" }));

    // Step 2: failed sleep (invalid duration).
    let mut s2 = blank_answer(
        2,
        "sleep",
        Some("wait"),
        "bogus",
        Settled::Failure(json!({
            "block": "sleep",
            "cause": "invalid",
            "step": 2,
            "reason": "`for`: invalid duration `bogus`",
        })),
    );
    s2.opened = Some(ts("2026-11-30T01:48:00Z"));
    s2.at = ts("2026-11-30T01:48:00Z");
    s2.attempts = None;
    s2.input = Some(json!({ "for": "bogus" }));

    // Step 3: open durable sleep until 02:15:00Z (10:15 +08:00).
    let wake = ts("2026-11-30T02:15:00Z");
    record.open.insert(
        3,
        OpenStep {
            number: 3,
            parent: None,
            block: "sleep".into(),
            object: json!({ "for": "25m" }),
            digest: "digest-3".into(),
            phase: Some("wait".into()),
            summary: "25m".into(),
            opened: ts("2026-11-30T01:50:00Z"),
            attempt: 0,
            expires: None,
            paused: None,
            work: Work::Sleep { until: wake },
            last_look: None,
        },
    );
    commit_fixture(&state, &mut record, &[s1, s2], &[]);

    let now = ts("2026-11-30T02:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };

    let run_view = build_run_view(&ctx).unwrap();
    for width in [100_usize, 72, 48] {
        let mut buf = Vec::new();
        render_run(
            &mut buf,
            &run_view,
            &RenderOpts {
                width,
                tz: tz_plus8(),
                now,
                full: false,
            },
        )
        .unwrap();
        let plain = strip_ansi(&String::from_utf8(buf).unwrap());
        assert_no_raw_json(&plain, &format!("sleep run view width={width}"));
        let lines: Vec<&str> = plain.lines().collect();
        let row_1_idx = lines.iter().position(|l| l.starts_with("    1 ✓")).unwrap();
        assert!(
            lines[row_1_idx].contains("sleep"),
            "width={width}:\n{plain}"
        );
        // Done sleep prints no `—` result line (next line starts step 2 or `15m` at 48 cols).
        let after_row_1 = if width < 50 {
            lines[row_1_idx + 2]
        } else {
            lines[row_1_idx + 1]
        };
        assert!(
            after_row_1.starts_with("    2 ✗"),
            "width={width}: done sleep should have no result line:\n{plain}"
        );
        let squashed = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            squashed.contains("sleeping until 10:15"),
            "width={width}: open sleep must show wake clock:\n{plain}"
        );
    }

    let run_json = serde_json::to_value(&run_view).unwrap();
    assert!(run_json["steps"][0].get("until").is_none(), "{run_json}");
    assert!(run_json["steps"][0]["attempts"].is_null(), "{run_json}");
    assert_eq!(
        run_json["steps"][2]["until"],
        json!(wake),
        "open sleep JSON must expose `until`: {run_json}"
    );
    assert_eq!(run_json["steps"][2]["state"], "running", "{run_json}");
    assert!(run_json["steps"][2]["attempts"].is_null(), "{run_json}");

    let opts = RenderOpts {
        width: 100,
        tz: tz_plus8(),
        now,
        full: false,
    };

    // Done sleep step view: Input `for  15m`, no Output section.
    let v1 = build_step_view(&ctx, 1).unwrap();
    let mut b1 = Vec::new();
    render_step(&mut b1, &v1, &opts).unwrap();
    let p1 = strip_ansi(&String::from_utf8(b1).unwrap());
    assert_no_raw_json(&p1, "done sleep step view");
    assert!(
        p1.contains("✓ sleep  15m")
            && p1.contains("── Input ")
            && p1.contains("for  15m")
            && !p1.contains("── Output "),
        "{p1}"
    );

    // Open sleep step view: Now shows full wake timestamp, Input shows `for  25m`, JSON carries
    // `until`.
    let v3 = build_step_view(&ctx, 3).unwrap();
    let v3_json = serde_json::to_value(&v3).unwrap();
    assert_eq!(v3_json["step"]["until"], json!(wake), "{v3_json}");
    let mut b3 = Vec::new();
    render_step(&mut b3, &v3, &opts).unwrap();
    let p3 = strip_ansi(&String::from_utf8(b3).unwrap());
    assert_no_raw_json(&p3, "open sleep step view");
    assert!(
        p3.contains("▸ sleep  25m")
            && p3.contains("── Now ")
            && p3.contains("sleeping until  Mon 2026-11-30 10:15:00 +08:00")
            && p3.contains("── Input ")
            && p3.contains("for  25m")
            && !p3.contains("── Output "),
        "{p3}"
    );

    // Narrow width (40 cols): the `Now` line wraps cleanly within 40 cells without clipping.
    let mut b3_narrow = Vec::new();
    render_step(
        &mut b3_narrow,
        &v3,
        &RenderOpts {
            width: 40,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let p3_narrow = strip_ansi(&String::from_utf8(b3_narrow).unwrap());
    let now_lines: Vec<&str> = p3_narrow
        .lines()
        .skip_while(|l| !l.starts_with("── Now "))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .collect();
    assert!(
        now_lines.len() >= 2,
        "sleep Now line must wrap at 40 cols:\n{p3_narrow}"
    );
    for line in &now_lines {
        assert!(
            line.width() <= 40,
            "sleep Now line exceeds 40 cols ({} cells): `{line}`\n{p3_narrow}",
            line.width()
        );
    }
    let now_squashed = now_lines
        .iter()
        .flat_map(|l| l.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        now_squashed, "sleeping until Mon 2026-11-30 10:15:00 +08:00",
        "wrapped sleep Now text must preserve full timestamp:\n{p3_narrow}"
    );
}

#[test]
fn workflow_call_cwd_shows_unwrapped_in_input_and_json() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    let long_cwd =
        "/Users/dev/My Workspace/rimz worktrees/deeply nested feature checkout with spaces";
    let mut c1 = blank_answer(
        1,
        "workflow",
        Some("review"),
        "name callee",
        Settled::Result(json!({ "ok": true })),
    );
    c1.attempts = None;
    c1.input = Some(json!({
        "args": { "pr": 42 },
        "cwd": long_cwd,
        "name": "callee",
    }));
    commit_fixture(&state, &mut record, &[], &[c1]);

    let now = ts("2026-11-30T02:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let step_view = build_step_view(&ctx, 1).unwrap();
    let step_json = serde_json::to_value(&step_view).unwrap();
    assert_eq!(step_json["step"]["input"]["cwd"], long_cwd, "{step_json}");

    // Render at narrow width (72 cols): `cwd` stays whole on one line so it remains copyable.
    let mut buf = Vec::new();
    render_step(
        &mut buf,
        &step_view,
        &RenderOpts {
            width: 72,
            tz: tz_plus8(),
            now,
            full: false,
        },
    )
    .unwrap();
    let plain = strip_ansi(&String::from_utf8(buf).unwrap());
    assert_no_raw_json(&plain, "workflow cwd step view");
    assert!(
        plain
            .lines()
            .any(|line| line.contains("cwd") && line.contains(long_cwd)),
        "workflow call `cwd` must print whole in Input:\n{plain}"
    );
}

#[test]
fn paused_run_and_step_timers_show_paused_state_rather_than_stale_expiry() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let paused_at = ts("2026-11-30T01:40:00Z");
    let stale_expiry = ts("2026-11-30T02:00:00Z");
    let now = ts("2026-11-30T03:00:00Z");

    // 1. Legacy run (`timeout: None`, stale `expires: Some`) with `bounds.paused` set:
    // header must show paused state, NEVER `gives up <stale_expiry>`.
    let mut legacy = base_record(id.clone(), root.clone());
    legacy.bounds.timeout = None;
    legacy.bounds.expires = Some(stale_expiry);
    legacy.bounds.paused = Some(Paused {
        since: paused_at,
        step: 2,
    });
    // Step 1: open enclosing workflow call with paused timeout.
    legacy.open.insert(
        1,
        OpenStep {
            number: 1,
            parent: None,
            block: "workflow".into(),
            object: json!({ "name": "review", "timeout": "1h" }),
            digest: "d1".into(),
            phase: Some("review".into()),
            summary: "name review".into(),
            opened: ts("2026-11-30T01:33:00Z"),
            attempt: 0,
            expires: Some(stale_expiry),
            paused: Some(Paused {
                since: paused_at,
                step: 2,
            }),
            work: Work::Workflow {
                give_up: None,
                skip_capacity: None,
            },
            last_look: None,
        },
    );
    // Step 2: open agent step waiting on the user with paused timeout.
    legacy.open.insert(
        2,
        OpenStep {
            number: 2,
            parent: Some(1),
            block: "agent".into(),
            object: json!({ "profile": "reviewer", "prompt": "Check", "timeout": "30m" }),
            digest: "d2".into(),
            phase: Some("review".into()),
            summary: "reviewer".into(),
            opened: ts("2026-11-30T01:34:00Z"),
            attempt: 1,
            expires: Some(stale_expiry),
            paused: Some(Paused {
                since: paused_at,
                step: 2,
            }),
            work: Work::Launch {
                launches: vec!["run_missing".into()],
                handle: Some("@bold-pillar".into()),
            },
            last_look: None,
        },
    );
    commit_fixture(&state, &mut legacy, &[], &[]);

    let ctx = BuildContext {
        state: &state,
        record: &legacy,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let opts = RenderOpts {
        width: 100,
        tz: tz_plus8(),
        now,
        full: false,
    };

    let run_view = build_run_view(&ctx).unwrap();
    let run_json = serde_json::to_value(&run_view).unwrap();
    assert_eq!(run_json["run"]["timeout_paused"]["step"], 2, "{run_json}");
    assert_eq!(
        run_json["steps"][0]["timeout_paused"]["step"], 2,
        "{run_json}"
    );
    assert_eq!(
        run_json["steps"][1]["timeout_paused"]["step"], 2,
        "{run_json}"
    );

    let mut run_buf = Vec::new();
    render_run(&mut run_buf, &run_view, &opts).unwrap();
    let run_plain = strip_ansi(&String::from_utf8(run_buf).unwrap());
    assert!(
        run_plain.contains("· timeout paused since 09:40 (step 2 waits on you)")
            && !run_plain.contains("gives up")
            && !run_plain.contains("10:00"),
        "paused legacy run must not print stale expiry:\n{run_plain}"
    );
    assert!(
        run_plain.contains("running · timeout paused since 09:40 (step 2 waits on you)"),
        "paused enclosing workflow row must surface pause:\n{run_plain}"
    );

    // Step 1 (enclosing workflow call): pause appears once in title line 2 (not duplicated in Now).
    let v1 = build_step_view(&ctx, 1).unwrap();
    let mut b1 = Vec::new();
    render_step(&mut b1, &v1, &opts).unwrap();
    let p1 = strip_ansi(&String::from_utf8(b1).unwrap());
    let p1_squashed = p1.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        p1_squashed.contains("timeout 1h paused since 09:40:00 (step 2 waits on you)"),
        "enclosing workflow step title must surface pause:\n{p1}"
    );
    assert_eq!(
        p1_squashed.matches("paused since").count(),
        1,
        "enclosing workflow step view must state pause once:\n{p1}"
    );
    let now_body: Vec<&str> = p1
        .lines()
        .skip_while(|l| !l.starts_with("── Now "))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .collect();
    assert_eq!(
        now_body,
        vec!["  running"],
        "enclosing workflow Now section should not duplicate pause:\n{p1}"
    );

    // Step 2 (the waiting step itself): title shows paused without repeating `(step 2 waits on
    // you)`.
    let v2 = build_step_view(&ctx, 2).unwrap();
    let mut b2 = Vec::new();
    render_step(&mut b2, &v2, &opts).unwrap();
    let p2 = strip_ansi(&String::from_utf8(b2).unwrap());
    assert!(
        p2.contains("timeout 30m paused since 09:40:00") && !p2.contains("(step 2 waits on you)"),
        "waiting step's own title should not repeat its own step number:\n{p2}"
    );

    // 2. Modern run (`timeout: Some("3h")`) with `bounds.paused` keeps the duration alongside
    //    pause,
    // and an ended run omits `timeout_paused` even if the field were left set.
    let mut modern = base_record(id, root);
    modern.bounds.timeout = Some("3h".into());
    modern.bounds.paused = Some(Paused {
        since: paused_at,
        step: 1,
    });
    commit_fixture(&state, &mut modern, &[], &[]);
    let m_ctx = BuildContext {
        state: &state,
        record: &modern,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let m_view = build_run_view(&m_ctx).unwrap();
    let mut mb = Vec::new();
    render_run(&mut mb, &m_view, &opts).unwrap();
    let m_plain = strip_ansi(&String::from_utf8(mb).unwrap());
    assert!(
        m_plain.contains("· timeout 3h paused since 09:40 (step 1 waits on you)"),
        "{m_plain}"
    );

    modern.ended = Some(Ended {
        ending: Ending::Canceled,
        at: now,
        open: Vec::new(),
    });
    let e_ctx = BuildContext {
        state: &state,
        record: &modern,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let e_view = build_run_view(&e_ctx).unwrap();
    let e_json = serde_json::to_value(&e_view).unwrap();
    assert!(
        e_json["run"].get("timeout_paused").is_none(),
        "ended run must omit timeout_paused: {e_json}"
    );
    let mut eb = Vec::new();
    render_run(&mut eb, &e_view, &opts).unwrap();
    let e_plain = strip_ansi(&String::from_utf8(eb).unwrap());
    assert!(
        e_plain.contains("· timeout 3h") && !e_plain.contains("paused"),
        "{e_plain}"
    );
}

#[test]
fn paused_timeout_elapsed_agrees_across_run_row_step_title_and_duration_column() {
    let (_dir, state, root) = setup_room();
    let id = sample_run_id();
    let mut record = base_record(id, root);

    // 1. Agent step: 5m budget, asked at +100s, answered at +400s, expired at +600s (10m elapsed).
    let mut s1 = blank_answer(
        1,
        "agent",
        Some("work"),
        "worker",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 1,
            "handle": "@bold-pillar",
            "reason": "the call ran past its timeout of 5m",
        })),
    );
    s1.opened = Some(ts("2026-11-30T01:00:00Z"));
    s1.at = ts("2026-11-30T01:10:00Z");
    s1.input = Some(json!({ "profile": "worker", "prompt": "Work", "timeout": "5m" }));
    s1.agent = Some(StepAgent {
        handle: Some("@bold-pillar".into()),
        provider: "claude".into(),
        session: None,
        run: None,
        transcript: None,
    });

    // 2. Enclosing workflow call: 10m budget, paused 5m under waiting child, expired at +15m.
    let mut s2 = blank_answer(
        2,
        "workflow",
        Some("work"),
        "name child",
        Settled::Failure(json!({
            "block": "workflow",
            "cause": "timeout",
            "step": 2,
            "reason": "the call ran past its timeout of 10m",
        })),
    );
    s2.opened = Some(ts("2026-11-30T01:00:00Z"));
    s2.at = ts("2026-11-30T01:15:00Z");
    s2.attempts = None;
    s2.input = Some(json!({ "name": "child", "timeout": "10m" }));

    // 3. Team step: 2h budget, paused 1h, expired at +3h (whole-hour elapsed prints short `3h`).
    let mut s3 = blank_answer(
        3,
        "team",
        Some("work"),
        "spot",
        Settled::Failure(json!({
            "block": "team",
            "cause": "timeout",
            "step": 3,
            "handle": "@glad-hazel",
            "reason": "the call ran past its timeout of 2h",
        })),
    );
    s3.opened = Some(ts("2026-11-30T01:00:00Z"));
    s3.at = ts("2026-11-30T04:00:00Z");
    s3.input = Some(json!({ "team": "spot", "prompt": "Ship", "timeout": "2h" }));

    // 4. Legacy timed-out step with no `opened` (`took_ms: None`): falls back to budget text.
    let mut s4 = blank_answer(
        4,
        "agent",
        Some("work"),
        "legacy",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 4,
            "reason": "the call ran past its timeout of 30m",
        })),
    );
    s4.opened = None;
    s4.at = ts("2026-11-30T04:30:00Z");

    // 5. Held step that timed out: elapsed time replaces budget while preserving the hold tail.
    let mut s5 = blank_answer(
        5,
        "agent",
        Some("work"),
        "queued",
        Settled::Failure(json!({
            "block": "agent",
            "cause": "timeout",
            "step": 5,
            "reason": "the call ran past its timeout of 30m while held by the room: queued",
        })),
    );
    s5.opened = Some(ts("2026-11-30T01:00:00Z"));
    s5.at = ts("2026-11-30T01:31:00Z");

    commit_fixture(&state, &mut record, &[s1, s2, s3, s4, s5], &[]);
    let now = ts("2026-11-30T05:00:00Z");
    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let opts = RenderOpts {
        width: 100,
        tz: tz_plus8(),
        now,
        full: false,
    };

    let run_view = build_run_view(&ctx).unwrap();
    let mut run_buf = Vec::new();
    render_run(&mut run_buf, &run_view, &opts).unwrap();
    let run_plain = strip_ansi(&String::from_utf8(run_buf).unwrap());
    let run_lines: Vec<&str> = run_plain.lines().collect();

    // Row 1: duration column `10m`, row reason `timed out after 10m` (not budget `5m`).
    let r1_idx = run_lines
        .iter()
        .position(|l| l.starts_with("    1 ✗"))
        .unwrap();
    assert!(
        run_lines[r1_idx].ends_with("10m"),
        "row 1 duration column:\n{}",
        run_lines[r1_idx]
    );
    assert!(
        run_lines[r1_idx + 1].contains("timed out after 10m")
            && !run_lines[r1_idx + 1].contains("timed out after 5m"),
        "row 1 failure reason must print elapsed 10m, not budget 5m:\n{run_plain}"
    );

    // Row 2: enclosing workflow call duration column `15m`, row reason `timed out after 15m`.
    let r2_idx = run_lines
        .iter()
        .position(|l| l.starts_with("    2 ✗"))
        .unwrap();
    assert!(
        run_lines[r2_idx].ends_with("15m"),
        "row 2 duration column:\n{}",
        run_lines[r2_idx]
    );
    assert!(
        run_lines[r2_idx + 1].contains("timed out after 15m")
            && !run_lines[r2_idx + 1].contains("timed out after 10m"),
        "row 2 failure reason must print elapsed 15m, not budget 10m:\n{run_plain}"
    );

    // Row 3: whole-hour elapsed 3h prints short `timed out after 3h` beside `3h00m` column.
    let r3_idx = run_lines
        .iter()
        .position(|l| l.starts_with("    3 ✗"))
        .unwrap();
    assert!(
        run_lines[r3_idx].ends_with("3h00m"),
        "row 3 duration column:\n{}",
        run_lines[r3_idx]
    );
    assert!(
        run_lines[r3_idx + 1].contains("timed out after 3h")
            && !run_lines[r3_idx + 1].contains("3h00m")
            && !run_lines[r3_idx + 1].contains("timed out after 2h"),
        "row 3 failure reason must print short elapsed 3h:\n{run_plain}"
    );

    // Row 4: legacy step with no `took_ms` falls back to budget `30m`.
    let r4_idx = run_lines
        .iter()
        .position(|l| l.starts_with("    4 ✗"))
        .unwrap();
    assert!(
        run_lines[r4_idx + 1].contains("timed out after 30m"),
        "legacy row 4 must fall back to budget 30m:\n{run_plain}"
    );

    // Row 5: held step preserves hold tail while naming elapsed 31m.
    let r5_idx = run_lines
        .iter()
        .position(|l| l.starts_with("    5 ✗"))
        .unwrap();
    assert!(
        run_lines[r5_idx + 1].contains("timed out after 31m while held by the room: queued"),
        "held row 5 must preserve tail with elapsed 31m:\n{run_plain}"
    );

    // Step titles agree verbatim with every run row above.
    for (step_num, expected_title) in [
        (1, "timed out after 10m"),
        (2, "timed out after 15m"),
        (3, "timed out after 3h ·"),
        (4, "timed out after 30m"),
        (5, "timed out after 31m"),
    ] {
        let sv = build_step_view(&ctx, step_num).unwrap();
        let mut sb = Vec::new();
        render_step(&mut sb, &sv, &opts).unwrap();
        let sp = strip_ansi(&String::from_utf8(sb).unwrap());
        assert!(
            sp.contains(expected_title),
            "step {step_num} title must contain `{expected_title}`:\n{sp}"
        );
    }
}

#[test]
fn open_step_activity_lookup_does_not_evict_unrelated_parse_cache_entries() {
    use rimz::agent_activity::{ToolRun, read_for_keys, touch};
    use rimz::agents::LaunchParams;
    use rimz::ids::Lane;
    use rimz::store::event::{AgentLaunchPayload, AgentLaunchState, EventEnvelope};

    let (_dir, state, root) = setup_room();
    let runtime = rimz::RuntimePaths::for_state(&state).unwrap();
    let store = rimz::Store::open(state.clone(), runtime.clone()).unwrap();
    let id = sample_run_id();
    let mut record = base_record(id.clone(), root.clone());
    let t_launch = ts("2026-11-30T05:30:00Z");
    let t1 = ts("2026-11-30T05:31:00Z");
    let t2 = ts("2026-11-30T05:40:00Z");
    let now = ts("2026-11-30T06:00:00Z");

    touch(&runtime, "codex", "sess-cached", ToolRun::Reset, false, t1).unwrap();
    let cached_path = fs::read_dir(&runtime.agent_activity_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .expect("cached touch file");

    let lead_sid = AgentSessionId::from("11111111-1111-4111-8111-111111111111");
    touch(
        &runtime,
        "claude",
        lead_sid.as_str(),
        ToolRun::Reset,
        false,
        t2,
    )
    .unwrap();

    let warmed = read_for_keys(&runtime, [("codex", "sess-cached")]);
    assert_eq!(warmed.len(), 1);
    assert_eq!(warmed[0].at, t1);

    let bytes = fs::read(&cached_path).unwrap();
    let mtime = fs::metadata(&cached_path).unwrap().modified().unwrap();
    let swapped = String::from_utf8(bytes)
        .unwrap()
        .replace(&t1.to_string(), &t2.to_string());
    fs::write(&cached_path, swapped).unwrap();
    let file = fs::OpenOptions::new()
        .write(true)
        .open(&cached_path)
        .unwrap();
    file.set_modified(mtime).unwrap();
    drop(file);

    let lead_run_id = RunId::parse("run_0190b8172c0070008000000000000299").unwrap();
    let mut lead_run = RunRecord::new(
        state.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        PermissionMode::Ask,
        "Check activity".into(),
        root.clone(),
    );
    lead_run.run_id = lead_run_id.clone();
    lead_run.agent_name = Some("glad-hazel".into());
    lead_run.agent_id = Some(lead_sid.clone());
    lead_run.launch_id = Some(lead_sid.clone());
    lead_run.workflow_step = Some(Pin {
        run: id.clone(),
        step: 1,
        attempt: 1,
    });
    rimz::harness::run::create(&state, &lead_run).unwrap();

    let lane: Lane =
        serde_json::from_value(json!({ "home": "trunk", "path": root, "name": "build" })).unwrap();
    let mut launch = EventEnvelope::agent_launched(
        state.workspace_id.clone(),
        "test-session",
        &AgentKind::new_unchecked("claude"),
        AgentLaunchPayload {
            agent_id: lead_sid.clone(),
            launch_id: Some(lead_sid.clone()),
            system_prompt_digest: None,
            agent_name: "glad-hazel".into(),
            agent_name_explicit: false,
            launch: LaunchParams {
                lane: Some(lane),
                ..Default::default()
            },
            state: AgentLaunchState::Bound,
            run_id: Some(lead_run_id.clone()),
            pane_id: Some(PaneId::parse("tmux:%21").unwrap()),
            runtime_owner: Some(rimz::pane::RuntimeOwner::new(
                rimz::pane::RuntimeOwnerKind::Agent,
                lead_sid.as_str(),
                std::process::id(),
                None,
            )),
            worktree_path: Some(root.display().to_string()),
            worktree_branch: None,
            prompt: None,
            description: None,
        },
    );
    launch.timestamp = t_launch;
    store.append_event(&launch).unwrap();

    record.open.insert(
        1,
        OpenStep {
            number: 1,
            parent: None,
            block: "agent".into(),
            object: json!({ "profile": "claude", "prompt": "Check activity" }),
            digest: "d1".into(),
            phase: Some("build".into()),
            summary: "claude".into(),
            opened: t_launch,
            attempt: 1,
            expires: None,
            paused: None,
            work: Work::Launch {
                launches: vec![lead_run_id.to_string()],
                handle: Some("@glad-hazel".into()),
            },
            last_look: None,
        },
    );
    commit_fixture(&state, &mut record, &[], &[]);

    let ctx = BuildContext {
        state: &state,
        record: &record,
        foreign_root: None,
        reader: &unscoped(),
        now,
    };
    let step_view = build_step_view(&ctx, 1).unwrap();
    assert_eq!(
        step_view
            .step
            .live
            .as_ref()
            .and_then(|live| live.last_activity),
        Some(t2),
        "open step must incorporate the holder's newer activity touch"
    );

    let after = read_for_keys(&runtime, [("codex", "sess-cached")]);
    let _ = fs::remove_dir_all(&runtime.root);
    assert_eq!(after.len(), 1);
    assert_eq!(
        after[0].at, t1,
        "one-shot open-step lookup must not prune unrelated entries from the parse cache"
    );
}
