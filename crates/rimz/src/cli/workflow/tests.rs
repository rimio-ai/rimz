use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::Timestamp;
use rimz::ids::WorkflowRunId;
use rimz::store::workflow_run::{
    Bounds, Ended, Ending, LogCursor, Origin, Record, Starter, VERSION,
};

use super::{Reading, listed_order};

#[test]
fn a_run_waiting_on_the_user_lists_first_then_the_newest() {
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let mut runs = [
        ("old", false, at(1)),
        ("asking", true, at(2)),
        ("new", false, at(3)),
    ];
    runs.sort_by_key(|(_, waits, created_at)| listed_order(*waits, *created_at));
    let names: Vec<&str> = runs.iter().map(|(name, ..)| *name).collect();
    assert_eq!(names, ["asking", "new", "old"]);
}

#[test]
fn wait_line_names_the_failed_step_when_the_ending_carries_one() {
    let id = WorkflowRunId::parse("wf_0190b8172c0070008000000000000001").unwrap();
    let ended = |ending: Ending| {
        let record = Record {
            version: VERSION,
            id: id.clone(),
            origin: Origin::Name("sample".to_owned()),
            checkout: PathBuf::from("/tmp/repo"),
            args: None,
            engine: 1,
            bounds: Bounds {
                launches: 50,
                steps: 10_000,
                parallel: 8,
                timeout: None,
                expires: None,
                paused: None,
            },
            give_up: None,
            skip_capacity: false,
            launches: 0,
            files: 1,
            log: LogCursor {
                generation: 1,
                length: 0,
                lines: 0,
            },
            display_log: 0,
            journal: 0,
            covered: None,
            open: BTreeMap::new(),
            owed: Vec::new(),
            ended: Some(Ended {
                ending,
                at: Timestamp::UNIX_EPOCH,
                open: Vec::new(),
            }),
            created_at: Timestamp::UNIX_EPOCH,
            starter: Starter::Hand,
            booked_tier: None,
            parent_run: None,
            depth: 0,
            report: false,
        };
        Reading::Ended(record).line()
    };
    assert_eq!(
        [
            ended(Ending::Failed {
                reason: "the call ran past its timeout of 3h".into(),
                step: Some(3),
                failure: None,
                launch_refused: false,
            }),
            ended(Ending::Failed {
                reason: "the run ran past its timeout".into(),
                step: None,
                failure: None,
                launch_refused: false,
            }),
        ],
        [
            "wf_0190b8172c0070008000000000000001 (sample): failed at step 3: the call ran past its timeout of 3h",
            "wf_0190b8172c0070008000000000000001 (sample): failed: the run ran past its timeout",
        ]
    );
}

#[test]
fn show_cli_accepts_positive_step_and_full_and_rejects_invalid_shapes() {
    use clap::Parser;
    let id = "wf_0190b8172c0070008000000000000001";
    assert!(crate::cli::Cli::try_parse_from(["rimz", "workflow", "show", id]).is_ok());
    assert!(crate::cli::Cli::try_parse_from(["rimz", "workflow", "show", id, "3"]).is_ok());
    assert!(
        crate::cli::Cli::try_parse_from(["rimz", "workflow", "show", id, "3", "--full"]).is_ok()
    );
    assert!(
        crate::cli::Cli::try_parse_from(["rimz", "workflow", "show", id, "3", "--json"]).is_ok()
    );

    // Non-positive or non-integer STEP and --full without STEP are clap usage errors (exit 2).
    for bad in [
        vec!["rimz", "workflow", "show", id, "0"],
        vec!["rimz", "workflow", "show", id, "-1"],
        vec!["rimz", "workflow", "show", id, "abc"],
        vec!["rimz", "workflow", "show", id, "--full"],
    ] {
        let err = crate::cli::Cli::try_parse_from(bad.clone()).unwrap_err();
        assert_eq!(err.exit_code(), 2, "expected exit 2 for {bad:?}");
    }
}

#[test]
fn wait_line_renders_done_result_in_readable_one_line_form() {
    use serde_json::json;

    let id = WorkflowRunId::parse("wf_0190b8172c0070008000000000000001").unwrap();
    let done = |result| {
        let record = Record {
            version: VERSION,
            id: id.clone(),
            origin: Origin::Name("sample".to_owned()),
            checkout: PathBuf::from("/tmp/repo"),
            args: None,
            engine: 1,
            bounds: Bounds {
                launches: 50,
                steps: 10_000,
                parallel: 8,
                timeout: None,
                expires: None,
                paused: None,
            },
            give_up: None,
            skip_capacity: false,
            launches: 0,
            files: 1,
            log: LogCursor {
                generation: 1,
                length: 0,
                lines: 0,
            },
            display_log: 0,
            journal: 0,
            covered: None,
            open: BTreeMap::new(),
            owed: Vec::new(),
            ended: Some(Ended {
                ending: Ending::Done { result },
                at: Timestamp::UNIX_EPOCH,
                open: Vec::new(),
            }),
            created_at: Timestamp::UNIX_EPOCH,
            starter: Starter::Hand,
            booked_tier: None,
            parent_run: None,
            depth: 0,
            report: false,
        };
        Reading::Ended(record).line()
    };

    let cases = [
        (json!({"said": "hi"}), "done → said hi"),
        (
            json!({"pr": "merged", "triage": "settled"}),
            "done → pr merged · triage settled",
        ),
        (
            json!({"a": 1, "b": 2, "c": 3, "d": 4}),
            "done → a 1 · b 2  +2 more fields",
        ),
        (
            json!({"items": [{"k": 1}, {"k": 2}], "nested": {"x": 1, "y": 2}}),
            "done → items 2 items · nested 2 fields",
        ),
        (json!("booked"), "done → booked"),
        (json!(null), "done → —"),
        (
            json!("first line\nsecond line\nthird line"),
            "done → first line  +2 more lines",
        ),
    ];
    for (result, expected_tail) in cases {
        let line = done(result);
        assert!(
            !line.contains('\n'),
            "wait line must stay on one line: {line:?}"
        );
        assert!(
            !line.contains('{') && !line.contains("\":"),
            "wait line must not emit raw JSON: {line}"
        );
        assert_eq!(
            line,
            format!("wf_0190b8172c0070008000000000000001 (sample): {expected_tail}")
        );
    }
}

#[test]
fn render_catalog_formats_blocks_sanitizes_per_line_and_handles_multi_pack_override() {
    use rimz::launcher::workflow_start::{CatalogEntry, CatalogOrigin, CatalogStatus};
    use rimz::packs::PackName;

    let pack = |name: &str| name.parse::<PackName>().unwrap();
    let entries = vec![
        CatalogEntry {
            name: "bad\x1b[31mname".into(),
            origin: CatalogOrigin::Home {
                overrides: vec![pack("crew"), pack("tools")],
            },
            repo_held: None,
            status: CatalogStatus::Loaded {
                description: "Line 1\nLine 2".into(),
                args: Some("{\n  // \x1b[31mnote\x1b[0m\n  x: string,\n}".into()),
            },
        },
        CatalogEntry {
            name: "broken".into(),
            origin: CatalogOrigin::Conflict {
                packs: vec![pack("crew"), pack("tools")],
            },
            repo_held: None,
            status: CatalogStatus::Error {
                error: "conflict\nline 2".into(),
            },
        },
    ];
    let mut out = anstream::StripStream::new(Vec::new());
    super::render_catalog(&entries, &mut out).unwrap();
    let rendered = String::from_utf8(out.into_inner()).unwrap();
    insta::assert_snapshot!(rendered, @r"
    bad\u{1b}[31mname [home, overrides crew, tools]
      Line 1\nLine 2
      args: {
              // \u{1b}[31mnote\u{1b}[0m
              x: string,
            }

    broken [conflict: crew, tools]
      error: conflict\nline 2
    ");
}

#[test]
fn render_catalog_formats_repo_overrides_and_held_rows() {
    use rimz::launcher::workflow_start::{CatalogEntry, CatalogOrigin, CatalogStatus};
    use rimz::packs::PackName;
    use rimz::trust::ItemState;

    let pack = |name: &str| name.parse::<PackName>().unwrap();
    let entries = vec![
        CatalogEntry {
            name: "deploy".into(),
            origin: CatalogOrigin::Repo {
                overrides_home: false,
                overrides: vec![],
            },
            repo_held: None,
            status: CatalogStatus::Loaded {
                description: "Deploy repo".into(),
                args: Some("{ env: string }".into()),
            },
        },
        CatalogEntry {
            name: "ship".into(),
            origin: CatalogOrigin::Repo {
                overrides_home: true,
                overrides: vec![pack("crew")],
            },
            repo_held: None,
            status: CatalogStatus::Loaded {
                description: "Ship repo".into(),
                args: None,
            },
        },
        CatalogEntry {
            name: "held-override".into(),
            origin: CatalogOrigin::Repo {
                overrides_home: true,
                overrides: vec![pack("crew")],
            },
            repo_held: Some(ItemState::New),
            status: CatalogStatus::Error {
                error: "repository item workflow:held-override is held (new); run `rimz trust grant workflow:held-override`".into(),
            },
        },
        CatalogEntry {
            name: "held-only".into(),
            origin: CatalogOrigin::Repo {
                overrides_home: false,
                overrides: vec![],
            },
            repo_held: Some(ItemState::Changed),
            status: CatalogStatus::Error {
                error: "repository item workflow:held-only is held (changed); run `rimz trust grant workflow:held-only`".into(),
            },
        },
    ];
    let mut out = anstream::StripStream::new(Vec::new());
    super::render_catalog(&entries, &mut out).unwrap();
    let rendered = String::from_utf8(out.into_inner()).unwrap();
    insta::assert_snapshot!(rendered, @r"
    deploy [repo]
      Deploy repo
      args: { env: string }

    ship [repo, overrides home, crew]
      Ship repo
      args: no args declared

    held-override [repo, overrides home, crew, held: new]
      error: repository item workflow:held-override is held (new); run `rimz trust grant workflow:held-override`

    held-only [repo, held: changed]
      error: repository item workflow:held-only is held (changed); run `rimz trust grant workflow:held-only`
    ");
}
