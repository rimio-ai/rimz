//! Integration coverage for `rimz coverage`.

use serde_json::Value;

use crate::common::Env;

/// The bare command answers the question a person actually has — what each
/// agent gives them — and leaves the mechanism grids behind `--wiring`.
#[test]
fn coverage_leads_with_the_user_facing_capabilities() {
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
        "CAPABILITY",
        "legend",
        "DETAIL",
        "state",
        "live",
        "history",
        "account",
        "ask",
        "subagents",
    ] {
        assert!(stdout.contains(needle), "missing {needle}:\n{stdout}");
    }
    for absent in ["WIRING — INTEGRATION CONCERNS", "WIRING — LIFECYCLE HOOKS"] {
        assert!(
            !stdout.contains(absent),
            "mechanism grid leaks into the default report: {absent}\n{stdout}"
        );
    }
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
        "no plan-approval gate",
        "SessionStart/UserPromptSubmit/Stop",
    ] {
        assert!(stdout.contains(needle), "missing {needle}:\n{stdout}");
    }
}

#[test]
fn coverage_json_emits_capabilities_and_gates_wiring() {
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
    assert!(report["capabilities"]["agents"].is_array(), "{report}");
    assert!(report["capabilities"]["rows"].is_array(), "{report}");
    assert!(report["coverage"].is_null(), "{report}");
    assert!(report["hooks_matrix"].is_null(), "{report}");

    let output = env
        .rimz()
        .args(["coverage", "--json", "--wiring"])
        .output()
        .expect("spawn coverage json wiring");
    let report: Value =
        serde_json::from_slice(&output.stdout).expect("coverage --json --wiring emits valid json");
    assert!(report["capabilities"]["rows"].is_array(), "{report}");
    assert!(report["coverage"]["rows"].is_array(), "{report}");
    assert!(report["hooks_matrix"]["rows"].is_array(), "{report}");
}

/// The published matrices are the same claim the adapters declare. A hand-edited
/// table that drifts from the code is the failure this pins: readers trust the
/// README, and the README has no other way to stay true.
#[test]
fn published_matrices_match_the_declared_capabilities() {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    const AGENTS: [(&str, &str); 18] = [
        ("Claude Code", "claude"),
        ("Codex", "codex"),
        ("Pi", "pi"),
        ("OpenCode", "opencode"),
        ("Antigravity", "antigravity"),
        ("Copilot", "copilot"),
        ("Droid", "droid"),
        ("Amp", "amp"),
        ("Kiro", "kiro"),
        ("Qwen", "qwen"),
        ("Kimi", "kimi"),
        ("Grok", "grok"),
        ("Hermes", "hermes"),
        ("Qoder", "qoder"),
        ("OMP", "omp"),
        ("Muse", "muse"),
        ("MiniMax Code", "minimax"),
        ("DeepSeek", "deepseek"),
    ];
    const CAPABILITIES: [&str; 6] = ["state", "live", "history", "account", "ask", "subagents"];

    let env = Env::new();
    let output = env
        .rimz()
        .args(["coverage", "--json"])
        .output()
        .expect("spawn coverage json");
    let report: Value = serde_json::from_slice(&output.stdout).expect("valid json");

    let agents: Vec<String> = report["capabilities"]["agents"]
        .as_array()
        .expect("agents array")
        .iter()
        .map(|agent| agent.as_str().expect("agent kind").to_owned())
        .collect();

    // kind -> capability -> mark, as the adapters declare it.
    let mut declared: BTreeMap<String, BTreeMap<String, char>> = BTreeMap::new();
    for row in report["capabilities"]["rows"].as_array().expect("rows") {
        let label = row["label"].as_str().expect("row label").to_owned();
        for (index, cell) in row["cells"].as_array().expect("cells").iter().enumerate() {
            let mark = match cell["state"].as_str().expect("cell state") {
                "ok" => '●',
                "partial" => '◐',
                "absent" => '✗',
                other => panic!("unknown cell state {other}"),
            };
            declared
                .entry(agents[index].clone())
                .or_default()
                .insert(label.clone(), mark);
        }
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (doc, heading) in [
        ("README.md", "## Agent compatibility matrix"),
        (
            "docs/reference/agent-support.md",
            "## The compatibility matrix",
        ),
    ] {
        let text = std::fs::read_to_string(root.join(doc)).expect("read published doc");
        // Scope to the matrix section, so a later table whose rows start with
        // an agent label cannot stand in for the matrix.
        let section: Vec<&str> = text
            .lines()
            .skip_while(|line| *line != heading)
            .skip(1)
            .take_while(|line| !line.starts_with("## "))
            .collect();
        assert!(!section.is_empty(), "{doc} has no `{heading}` section");
        for (display, kind) in AGENTS {
            let rows: Vec<&str> = section
                .iter()
                .copied()
                .filter(|line| {
                    line.starts_with('|')
                        && line
                            .split('|')
                            .nth(1)
                            .is_some_and(|cell| cell.trim() == display)
                })
                .collect();
            // A rebase conflict resolved by keeping both sides leaves two rows;
            // checking only the first would let the second pass unread.
            let [row] = rows.as_slice() else {
                panic!(
                    "{doc} `{heading}` must carry exactly one row for {display}, found {}",
                    rows.len()
                );
            };
            let marks: Vec<char> = row
                .split('|')
                .filter_map(|cell| {
                    let cell = cell.trim();
                    matches!(cell, "●" | "◐" | "✗").then(|| cell.chars().next().expect("mark"))
                })
                .collect();
            assert_eq!(
                marks.len(),
                CAPABILITIES.len(),
                "{doc} row for {display} must carry one mark per capability, found {marks:?}"
            );
            for (capability, published) in CAPABILITIES.into_iter().zip(marks) {
                let declared = declared[kind][capability];
                assert_eq!(
                    published, declared,
                    "{doc} publishes {published} for {display} {capability}; \
                     the adapter declares {declared}. Update the table or the adapter."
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
        .expect("capability grid");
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

        // Verify the serialized JSON emits the eight areas in Area::ALL order.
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
