use serde_json::Value;

use crate::common::Env;

#[test]
fn coverage_leads_with_the_user_facing_features() {
    let env = Env::new();
    let output = env.rimz().arg("coverage").output().expect("spawn coverage");
    assert!(
        output.status.success(),
        "coverage failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");

    for needle in [
        "RimZ coverage",
        "WHAT EACH AGENT GIVES YOU",
        "Observability",
        "Sessions and usage",
        "Control",
        "Live status",
        "Human-in-the-loop",
        "Plan and quota",
        "Launch configuration",
        "FEATURE",
        "legend",
        "● proven",
        "◐ partial",
        "✗ unsupported",
        "? untested",
        "– n/a",
        "action report",
        "DETAIL",
    ] {
        assert!(stdout.contains(needle), "missing `{needle}`:\n{stdout}");
    }
    for absent in ["WIRING — INTEGRATION CONCERNS", "WIRING — LIFECYCLE HOOKS"] {
        assert!(
            !stdout.contains(absent),
            "mechanism grid leaks into default report: {absent}\n{stdout}"
        );
    }

    let detail = stdout.split_once("DETAIL").expect("DETAIL block").1;
    assert!(
        !detail.contains("● ") && !detail.contains("? "),
        "DETAIL must list only ◐, ✗, and – cells:\n{detail}"
    );
}

#[test]
fn coverage_wiring_adds_the_mechanism_matrices() {
    let env = Env::new();
    let output = env
        .rimz()
        .args(["coverage", "--wiring"])
        .output()
        .expect("spawn coverage --wiring");
    assert!(
        output.status.success(),
        "coverage --wiring failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");

    for needle in [
        "WHAT EACH AGENT GIVES YOU",
        "WIRING — INTEGRATION CONCERNS",
        "WIRING — LIFECYCLE HOOKS",
        "CONCERN",
        "SIGNAL",
        "plan",
        "remote",
        "compaction_ended",
    ] {
        assert!(stdout.contains(needle), "missing `{needle}`:\n{stdout}");
    }
}

#[test]
fn coverage_json_emits_features_capabilities_and_gates_wiring() {
    let env = Env::new();
    let output = env
        .rimz()
        .args(["coverage", "--json"])
        .output()
        .expect("spawn coverage json");
    assert!(
        output.status.success(),
        "coverage --json failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let report: Value =
        serde_json::from_slice(&output.stdout).expect("coverage --json emits valid json");
    let features = report["features"]["rows"]
        .as_array()
        .expect("features.rows");
    assert_eq!(features.len(), 13, "{report}");
    assert!(
        features
            .iter()
            .all(|row| row["group"].as_str().is_some_and(|g| !g.is_empty())),
        "every feature row must carry group: {report}"
    );
    let capabilities = report["capabilities"]["rows"]
        .as_array()
        .expect("capabilities.rows");
    assert_eq!(capabilities.len(), 6, "{report}");
    assert!(
        capabilities.iter().all(|row| row.get("group").is_none()),
        "capability rows must omit group: {report}"
    );
    assert!(report["coverage"].is_null(), "{report}");
    assert!(report["hooks_matrix"].is_null(), "{report}");

    let output = env
        .rimz()
        .args(["coverage", "--json", "--wiring"])
        .output()
        .expect("spawn coverage json wiring");
    let report: Value =
        serde_json::from_slice(&output.stdout).expect("coverage --json --wiring emits valid json");
    let wiring = report["coverage"]["rows"]
        .as_array()
        .expect("coverage.rows");
    assert_eq!(wiring.len(), 17, "{report}");
    assert!(wiring.iter().all(|row| row.get("group").is_none()));

    let lifecycle = report["hooks_matrix"]["rows"]
        .as_array()
        .expect("hooks_matrix.rows");
    assert_eq!(lifecycle.len(), 10, "{report}");
    assert!(lifecycle.iter().all(|row| row.get("group").is_none()));

    let valid_states = ["ok", "partial", "absent", "untested", "not_applicable"];
    for grid_key in ["features", "capabilities", "coverage", "hooks_matrix"] {
        let agents = report[grid_key]["agents"].as_array().expect("agents array");
        for row in report[grid_key]["rows"].as_array().expect("rows array") {
            let cells = row["cells"].as_array().expect("cells array");
            assert_eq!(cells.len(), agents.len(), "{grid_key}/{}", row["label"]);
            for cell in cells {
                let state = cell["state"].as_str().expect("cell state");
                assert!(
                    valid_states.contains(&state),
                    "unexpected cell state `{state}` in {grid_key}/{}",
                    row["label"]
                );
                assert!(
                    cell["detail"].as_str().is_some_and(|d| !d.is_empty()),
                    "empty cell detail in {grid_key}/{}",
                    row["label"]
                );
            }
        }
    }
}

#[test]
fn pasted_console_blocks_match_the_printed_report() {
    let env = Env::new();
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (doc, args) in [
        ("docs/reference/cli/maintenance.md", &["coverage"][..]),
        (
            "docs/internals/agents/adapter.md",
            &["coverage", "--wiring"][..],
        ),
    ] {
        let command = format!("rimz {}", args.join(" "));
        let text = std::fs::read_to_string(root.join(doc)).expect("read published doc");
        let (_, rest) = text
            .split_once(&format!("```console\n$ {command}\n"))
            .unwrap_or_else(|| panic!("{doc} carries no `$ {command}` console block"));
        let (block, _) = rest.split_once("\n```").expect("block closes with a fence");

        let output = env.rimz().args(args).output().expect("spawn coverage");
        assert!(
            output.status.success(),
            "{command} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("utf8");
        let mut printed = stdout.lines();
        for line in block.lines().filter(|line| !matches!(*line, "..." | "…")) {
            assert!(
                printed.any(|candidate| candidate == line),
                "the `$ {command}` block in {doc} drifted at this line; recapture it:\n{line}"
            );
        }
    }
}

#[test]
fn coverage_appends_loaded_plugins_as_untested_in_every_grid() {
    let env = Env::new();
    let reg = env
        .rimz()
        .args(["agents", "register", "testbot"])
        .output()
        .expect("register testbot");
    assert!(
        reg.status.success(),
        "register failed: {}",
        String::from_utf8_lossy(&reg.stderr)
    );

    let json_out = env
        .rimz()
        .args(["coverage", "--json", "--wiring"])
        .output()
        .expect("coverage json wiring with plugin");
    assert!(
        json_out.status.success(),
        "coverage --json --wiring failed: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let report: Value = serde_json::from_slice(&json_out.stdout).expect("valid json");
    let builtin_count = report["adapters"].as_array().expect("adapters").len();

    for grid_key in ["features", "capabilities", "coverage", "hooks_matrix"] {
        let agents = report[grid_key]["agents"].as_array().expect("agents");
        assert_eq!(agents.len(), builtin_count + 1, "{grid_key}");
        assert_eq!(
            agents.last().and_then(Value::as_str),
            Some("testbot"),
            "plugin must follow built-ins in {grid_key}"
        );
        for row in report[grid_key]["rows"].as_array().expect("rows") {
            let cells = row["cells"].as_array().expect("cells");
            let plugin_cell = cells.last().expect("plugin cell");
            assert_eq!(
                plugin_cell["state"].as_str(),
                Some("untested"),
                "plugin cell must be untested in {grid_key}/{}",
                row["label"]
            );
        }
    }

    let human_out = env
        .rimz()
        .arg("coverage")
        .output()
        .expect("coverage human with plugin");
    assert!(human_out.status.success());
    let stdout = String::from_utf8(human_out.stdout).expect("utf8");
    let (grids_part, detail_part) = stdout.split_once("DETAIL").expect("DETAIL block");
    assert!(
        grids_part
            .lines()
            .any(|line| line.split_whitespace().next() == Some("testbot") && line.contains('?')),
        "plugin row missing from human grid:\n{grids_part}"
    );
    assert!(
        !detail_part.lines().any(|line| line.trim() == "testbot"),
        "all-untested plugin must not appear in DETAIL:\n{detail_part}"
    );
}

#[test]
fn coverage_reports_support_levels_and_progress_in_human_output() {
    let env = Env::new();
    let output = env.rimz().arg("coverage").output().expect("spawn coverage");
    assert!(
        output.status.success(),
        "coverage failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");

    let header = stdout.find("RimZ coverage").expect("header");
    let levels = stdout.find("SUPPORT LEVELS").expect("support levels");
    let missing = stdout.find("MISSING FOR USABLE").expect("missing section");
    let grid = stdout
        .find("WHAT EACH AGENT GIVES YOU")
        .expect("feature grid");
    assert!(
        header < levels && levels < missing && missing < grid,
        "unexpected section order:\n{stdout}"
    );

    let levels_block = &stdout[levels..missing];
    for (kind, version) in [
        ("claude", "2.1.345"),
        ("codex", "0.177.1"),
        ("antigravity", "1.5.29"),
        ("grok", "2.0.15"),
        ("deepseek", "0.20.2"),
    ] {
        let line = levels_block
            .lines()
            .find(|line| line.split_whitespace().next() == Some(kind))
            .unwrap_or_else(|| panic!("missing `{kind}` row in SUPPORT LEVELS:\n{levels_block}"));
        assert!(
            line.contains(version) && line.contains("Usable") && !line.contains("not yet Usable"),
            "expected `{kind}` at Usable with `{version}`: {line}"
        );
    }

    for (kind, version) in [("amp", "none"), ("pi", "1.9.1")] {
        let line = levels_block
            .lines()
            .find(|line| line.split_whitespace().next() == Some(kind))
            .unwrap_or_else(|| panic!("missing `{kind}` row in SUPPORT LEVELS:\n{levels_block}"));
        assert!(
            line.contains(version) && line.contains("not yet Usable"),
            "expected `{kind}` at not yet Usable with version `{version}`: {line}"
        );
    }

    let missing_block = &stdout[missing..grid];
    let amp_missing = missing_block
        .lines()
        .find(|line| line.split_whitespace().next() == Some("amp"))
        .unwrap_or_else(|| panic!("missing amp row in MISSING FOR USABLE:\n{missing_block}"));
    for element in [
        "state.turn_starts (untested)",
        "state.turn_ends (untested)",
        "asks.permission_waiting (untested)",
        "asks.question_waiting (unsupported)",
        "live_figures.context_fill (unsupported)",
        "deliver.interrupt (untested)",
        "deliver.send_now (untested)",
        "deliver.queue (untested)",
    ] {
        assert!(
            amp_missing.contains(element),
            "amp missing `{element}`: {amp_missing}"
        );
    }
    for usable in ["claude", "codex", "antigravity", "grok", "deepseek"] {
        assert!(
            !missing_block
                .lines()
                .any(|line| line.split_whitespace().next() == Some(usable)),
            "Usable adapter `{usable}` should not appear in MISSING FOR USABLE:\n{missing_block}"
        );
    }
}

#[test]
fn coverage_json_includes_adapter_support_levels_with_and_without_wiring() {
    const AREAS: [&str; 8] = [
        "state",
        "live_figures",
        "history",
        "account",
        "asks",
        "subagents",
        "control",
        "launch",
    ];
    let env = Env::new();
    for args in [
        &["coverage", "--json"][..],
        &["coverage", "--json", "--wiring"][..],
    ] {
        let output = env.rimz().args(args).output().expect("spawn coverage json");
        assert!(
            output.status.success(),
            "rimz {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("utf8");
        let report: Value = serde_json::from_str(&stdout).expect("valid json");
        let adapters = report["adapters"]
            .as_array()
            .unwrap_or_else(|| panic!("missing top-level `adapters` array for {args:?}: {report}"));
        let cap_agents: Vec<&str> = report["capabilities"]["agents"]
            .as_array()
            .expect("capabilities.agents")
            .iter()
            .map(|value| value.as_str().expect("agent string"))
            .collect();
        let adapter_kinds: Vec<&str> = adapters
            .iter()
            .map(|entry| entry["kind"].as_str().expect("adapter.kind"))
            .collect();
        assert_eq!(adapter_kinds, cap_agents, "report order for {args:?}");

        let first_progress = stdout
            .split_once("\"progress\": {")
            .expect("first adapter progress block")
            .1;
        let mut last_pos = 0usize;
        for area in AREAS {
            let key = format!("\"{area}\":");
            let pos = first_progress
                .find(&key)
                .unwrap_or_else(|| panic!("missing `{key}` in serialized progress"));
            assert!(
                pos >= last_pos,
                "progress area `{area}` out of canonical Area::ALL order"
            );
            last_pos = pos;
        }

        for entry in adapters {
            let progress = entry["progress"].as_object().expect("progress object");
            assert_eq!(
                progress.len(),
                AREAS.len(),
                "progress area count for {}",
                entry["kind"]
            );
            for area in AREAS {
                let supplied = progress[area]["supplied"].as_u64().expect("supplied");
                let applicable = progress[area]["applicable"].as_u64().expect("applicable");
                assert!(
                    supplied <= applicable,
                    "{} {area}: {supplied}/{applicable}",
                    entry["kind"]
                );
            }
            assert!(
                entry["missing"].is_array(),
                "missing array always present for {}",
                entry["kind"]
            );
        }

        let by_kind = |kind: &str| {
            adapters
                .iter()
                .find(|entry| entry["kind"].as_str() == Some(kind))
                .unwrap_or_else(|| panic!("missing adapter `{kind}`"))
        };

        for (kind, expected_version) in [
            ("claude", "2.1.345"),
            ("codex", "0.177.1"),
            ("antigravity", "1.5.29"),
            ("grok", "2.0.15"),
            ("deepseek", "0.20.2"),
        ] {
            let entry = by_kind(kind);
            assert_eq!(entry["level"].as_str(), Some("usable"), "{kind}");
            assert_eq!(
                entry["tested_version"].as_str(),
                Some(expected_version),
                "{kind}"
            );
            assert_eq!(
                entry["missing"].as_array().expect("missing").len(),
                0,
                "{kind}"
            );
        }

        let amp = by_kind("amp");
        assert_eq!(amp["level"].as_str(), Some("not_yet_usable"));
        assert!(amp["tested_version"].is_null());
        let amp_missing = amp["missing"].as_array().expect("amp missing");
        assert_eq!(amp_missing.len(), 8);
        assert!(amp_missing.iter().all(|item| {
            let expected = match item["id"].as_str() {
                Some("asks.question_waiting" | "live_figures.context_fill") => "unsupported",
                _ => "untested",
            };
            item["outcome"].as_str() == Some(expected)
        }));

        let pi = by_kind("pi");
        assert_eq!(pi["level"].as_str(), Some("not_yet_usable"));
        assert_eq!(pi["tested_version"].as_str(), Some("1.9.1"));
        assert_eq!(
            pi["missing"],
            serde_json::json!([{"id": "asks.permission_waiting", "outcome": "untested"}])
        );
    }
}
