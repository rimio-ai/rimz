use super::super::detect::GuardSite;
use super::super::shapes::Member;
use super::super::sources::Source;
use super::*;

#[test]
fn survey_flag_errors_are_stable() {
    let cases: &[(&[&str], String)] = &[
        (
            &["--path"],
            "atlas survey --path requires a value".to_owned(),
        ),
        (
            &["--path", "src", "--path", "src"],
            "atlas survey --path may only be passed once".to_owned(),
        ),
        (
            &["--top", "3", "--top", "4"],
            "atlas survey --top may only be passed once".to_owned(),
        ),
        (
            &["--top", "0"],
            "atlas survey --top must be greater than zero".to_owned(),
        ),
        (
            &["--top", "x"],
            "atlas survey --top requires a positive integer".to_owned(),
        ),
        (
            &["--top", "3", "--top", "0"],
            "atlas survey --top must be greater than zero".to_owned(),
        ),
        (
            &["--by", "bogus"],
            "atlas survey --by must be one of code, esc, churn, pace, cx, tc, depth".to_owned(),
        ),
        (
            &["--by", "code", "--by", "bogus"],
            "atlas survey --by must be one of code, esc, churn, pace, cx, tc, depth".to_owned(),
        ),
        (
            &["--wat"],
            "unknown atlas survey argument `--wat`".to_owned(),
        ),
        (
            &["--all", "--all"],
            "atlas survey --all may only be passed once".to_owned(),
        ),
        (
            &["--indexed", "--indexed"],
            "atlas survey --indexed may only be passed once".to_owned(),
        ),
        (
            &["--indexed", "--section", "rank"],
            "atlas survey --indexed requires --section to include assemblers".to_owned(),
        ),
        (
            &["--restamp", "--restamp"],
            "atlas survey --restamp may only be passed once".to_owned(),
        ),
        (
            &["--json", "--json"],
            "atlas survey --json may only be passed once".to_owned(),
        ),
        (&["--out"], "atlas survey --out requires a value".to_owned()),
        (
            &["--out", "report.json", "--out", "report.json"],
            "atlas survey --out may only be passed once".to_owned(),
        ),
        (
            &["--out", "report.json", "--out", ""],
            "atlas survey --out requires a non-empty path".to_owned(),
        ),
        (
            &["--section"],
            "atlas survey --section requires a value".to_owned(),
        ),
        (
            &["--section", "rank", "--section", "x"],
            "atlas survey --section may only be passed once".to_owned(),
        ),
        (
            &["--section", ","],
            "atlas survey --section requires at least one section name".to_owned(),
        ),
    ];
    for (raw, expected) in cases {
        let args = raw.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            parse_args(&args).unwrap_err().to_string(),
            *expected,
            "{raw:?}"
        );
    }
    for raw in [
        vec!["--wat", "--help"],
        vec!["--help", "--wat"],
        vec!["--path", "--help"],
        vec!["--wat", "-h"],
    ] {
        let args = raw.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        assert!(parse_args(&args).unwrap().is_none(), "{raw:?}");
    }
    let parsed = parse_args(&["--out", "--json"].map(String::from))
        .unwrap()
        .unwrap();
    assert_eq!(parsed.output.out.as_deref(), Some(Path::new("--json")));
    assert!(!parsed.output.json);
}

#[test]
fn debt_keeps_upward_admissions_overlap_and_missing_rules() {
    let root = tempfile::tempdir().unwrap();
    for (path, text) in [
        (
            "Cargo.toml",
            "[package]\nname='probe'\nversion='0.0.0'\nedition='2024'",
        ),
        (
            "src/lib.rs",
            "mod low; mod middle; mod high; mod reviewed; mod missing;",
        ),
        ("src/low.rs", "pub fn f() {}"),
        (
            "src/middle/child.rs",
            "fn f() { crate::low::f(); crate::high::f(); crate::reviewed::f(); crate::missing::f(); }",
        ),
        ("src/high.rs", "pub fn f() {}"),
        ("src/reviewed.rs", "pub fn f() {}"),
        ("src/missing.rs", "pub fn f() {}"),
        (
            "docs/contributing/refactor-ledger.md",
            "## Admission intents\n\n| edge | sites | intent |\n| --- | --- | --- |\n| `middle` → `reviewed` | 1 | keep |\n",
        ),
    ] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let target = Target {
        version: 5,
        layers: vec![
            vec!["low".into()],
            vec!["middle".into()],
            vec!["high".into(), "reviewed".into(), "missing".into()],
        ],
        modules: ["src/middle", "src/middle/child.rs", "src/absent"]
            .map(|path| target::ModuleRule {
                path: path.into(),
                allowed_dependencies: Some(vec!["high".into(), "reviewed".into()]),
                upward_dependencies: None,
                surface_budget: 10,
                config_line: 1,
            })
            .to_vec(),
        strangler: vec![],
        verdicts: vec![],
    };
    let facts = Facts::load(root.path(), Path::new(".")).unwrap();
    let ledger = ledger::load(root.path()).unwrap().unwrap();
    let debt = recorded_debt(&target, Some(&ledger), &facts, Path::new("."));
    assert_eq!(debt.rules.len(), 2);
    for row in &debt.rules {
        assert_eq!(row.upward_sites, 3);
        assert_eq!(
            (
                &*row.reviewed[0].provider,
                row.reviewed[0].sites,
                &*row.reviewed[0].intent
            ),
            ("reviewed", 1, "keep")
        );
        assert_eq!(
            (&*row.unreviewed[0].provider, row.unreviewed[0].sites),
            ("high", 1)
        );
        assert_eq!(
            (&*row.unadmitted[0].provider, row.unadmitted[0].sites),
            ("missing", 1)
        );
        assert_eq!(
            (
                row.reviewed.len(),
                row.unreviewed.len(),
                row.unadmitted.len()
            ),
            (1, 1, 1)
        );
    }
}

#[test]
fn survey_default_families_are_filtered_all_with_identical_drop_tallies() {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "--quiet"]);
    for (path, text) in [
        ("Cargo.toml", "[package]\nname='probe'\nversion='0.0.0'\nedition='2024'".to_owned()),
        ("src/lib.rs", "mod store; mod a; mod b; mod c;".to_owned()),
        ("src/store.rs", "pub fn first() {} pub enum Phase { Ready } pub struct S { pub phase: Phase } impl S { pub fn is_ready(&self) -> bool { true } }".to_owned()),
        ("src/a.rs", "fn a(s: &crate::store::S, v: &[u8]) { if s.phase == crate::store::Phase::Ready {} if s.is_ready() {} if v.is_empty() {} }".to_owned()),
        ("src/b.rs", "fn b(s: &crate::store::S, v: &[u8]) { if s.phase == crate::store::Phase::Ready {} if s.is_ready() {} if v.is_empty() {} }".to_owned()),
        ("src/c.rs", "fn c(s: &crate::store::S, v: &[u8]) { if s.phase == crate::store::Phase::Ready {} if s.is_ready() {} if v.is_empty() {} }".to_owned()),
    ] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    for module in ["a", "b", "c"] {
        let mut text =
            std::fs::read_to_string(root.path().join(format!("src/{module}.rs"))).unwrap();
        for (name, call) in [
            (
                "assembly",
                "crate::store::first(); crate::other::second(); crate::other::third();",
            ),
            (
                "vocabulary",
                "std::fs::metadata(\"a\"); std::fs::read(\"a\"); std::fs::write(\"b\", \"c\");",
            ),
        ] {
            text.push_str(&format!(
                "\nfn {name}() {{\n{}\n}}\n",
                format!("{call}\n").repeat(45)
            ));
        }
        std::fs::write(root.path().join(format!("src/{module}.rs")), text).unwrap();
    }
    std::fs::write(
        root.path().join("src/other.rs"),
        "pub fn second() {} pub fn third() {} ",
    )
    .unwrap();
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-qm", "fixture"]);
    let mut facts = Facts::load(root.path(), Path::new(".")).unwrap();
    facts.attach_history().unwrap();
    facts.metrics = Some(super::super::metrics::MetricsReport {
        module_scores: BTreeMap::new(),
        functions: vec![],
    });
    let default = build_report(
        root.path(),
        &facts,
        Path::new("."),
        RankBy::Accretion,
        false,
    )
    .unwrap();
    let all = build_report(root.path(), &facts, Path::new("."), RankBy::Accretion, true).unwrap();
    assert_eq!(
        (
            default.footer.guard_families_dropped_as_std_idiom,
            default.footer.guard_families_dropped_as_predicate_use,
        ),
        (
            all.footer.guard_families_dropped_as_std_idiom,
            all.footer.guard_families_dropped_as_predicate_use,
        )
    );
    assert_eq!(
        (
            default.footer.shape_families_dropped_as_std_vocabulary,
            default.footer.shape_families_below_finding_gate,
            default.footer.shape_families_dropped_as_one_module_api,
        ),
        (
            all.footer.shape_families_dropped_as_std_vocabulary,
            all.footer.shape_families_below_finding_gate,
            all.footer.shape_families_dropped_as_one_module_api,
        )
    );
    assert_eq!(
        default
            .guards
            .iter()
            .map(|family| &family.key)
            .collect::<Vec<_>>(),
        all.guards
            .iter()
            .filter(|family| family.key.contains("Phase::Ready"))
            .map(|family| &family.key)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        default
            .shapes
            .iter()
            .map(|family| &family.name)
            .collect::<Vec<_>>(),
        all.shapes
            .iter()
            .filter(|family| family.name.contains("first") && family.name.contains("second"))
            .map(|family| &family.name)
            .collect::<Vec<_>>()
    );
    assert!(!default.shapes.is_empty());
    assert!(all.shapes.len() > default.shapes.len());
    assert!(!default.guards.is_empty());
    assert!(all.guards.len() > default.guards.len());
}

#[test]
fn assemblers_count_distinct_scope_modules_a_function_calls_into() {
    let report = super::super::syntax::analyze_sources(
        &[
            Source::new(
                "crates/demo/src/cli.rs",
                "use crate::agents;\nuse crate::config::Config;\nuse crate::store::open;\nfn run() {\n    open();\n    agents::list();\n    agents::catalog::load();\n    Config::load();\n    crate::mux::attach();\n    crate::Paths::load();\n    self::helper();\n    value.finish();\n}\nfn light() { open(); Config::load(); }\nfn helper() {}\n",
            ),
            Source::new("crates/demo/src/agents.rs", ""),
        ],
        &BTreeSet::new(),
    );
    let known = ["cli", "agents", "agents::catalog", "config", "store", "mux"]
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();

    let rows = assemblers(
        &report.files,
        &known,
        &BTreeSet::new(),
        Path::new("crates/demo/src"),
    );

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].function, "run");
    assert_eq!(rows[0].callees, 6);
    assert_eq!(
        rows[0]
            .providers
            .iter()
            .map(|provider| (provider.provider.as_str(), provider.sites))
            .collect::<Vec<_>>(),
        [
            ("agents", 2),
            ("(root)", 1),
            ("config", 1),
            ("mux", 1),
            ("store", 1)
        ]
    );
}

#[test]
fn survey_output_is_bounded_by_top() {
    let rows = (0..30)
        .map(|index| Row {
            module: format!("module-{index}"),
            code: index,
            ..Row::default()
        })
        .collect::<Vec<_>>();
    let shapes = (0..30)
        .map(|index| ShapeFamily {
            finding: true,
            name: format!("shape-{index}"),
            members: vec![Member {
                path: PathBuf::from(format!("src/shape-{index}.rs")),
                line: 1,
                name: "work".to_owned(),
                sloc: 40,
            }],
            files: 1,
            mean_sloc: 40.0,
            sloc_in_play: 40.0,
            score: 40.0,
            siblings: 0,
            role: None,
            provider: None,
        })
        .collect();
    let guards = (0..30)
        .map(|index| GuardFamily {
            finding: true,
            key: format!("guard-{index}"),
            files: 3,
            sites: 3,
            locations: vec![GuardSite {
                path: PathBuf::from(format!("src/guard-{index}.rs")),
                line: 1,
                kind: "if".to_owned(),
            }],
        })
        .collect();
    let hot = (0..30)
        .map(|index| Hotspot {
            function: format!("hot-{index}"),
            path: PathBuf::from(format!("src/hot-{index}.rs")),
            line: 1,
            cyclomatic: 26.0,
            cognitive: 29.0,
            sloc: 118.0,
            cx: 12.7,
            churn: 1.0,
            hot: 1.0,
        })
        .collect();
    let report = Report {
        path: PathBuf::from("src"),
        probes: Vec::new(),
        rank: Rank {
            totals: rank::totals(&rows),
            rows,
        },
        hot,
        assemblers: Vec::new(),
        assemblers_indexed: false,
        debt: Debt {
            configured: true,
            rules: (0..30)
                .map(|index| DebtRow {
                    path: PathBuf::from(format!("src/rule-{index}")),
                    upward_sites: 30 - index,
                    reviewed: vec![ReviewedSites {
                        provider: "cli".to_owned(),
                        sites: 30 - index - 1,
                        intent: "keep".to_owned(),
                    }],
                    unreviewed: vec![ProviderSites {
                        provider: "cli::render".to_owned(),
                        sites: 1,
                    }],
                    unadmitted: Vec::new(),
                })
                .collect(),
            stranglers: vec![StranglerRow {
                path: PathBuf::from("src/store"),
                symbol: "legacy_open".to_owned(),
                current: 2,
                baseline: 3,
            }],
        },
        cycles: vec![Cycle {
            a: "(crate)".to_owned(),
            b: "harness".to_owned(),
            a_to_b: 2,
            b_to_a: 20,
            same_layer: None,
        }],
        shapes,
        guards,
        footer: Footer {
            history_commits: 100,
            pace_window: 25,
            parse_failures: 0,
            shape_families_dropped_as_std_vocabulary: 6,
            shape_families_below_finding_gate: 3,
            shape_families_dropped_as_one_module_api: 2,
            guard_families_dropped_as_std_idiom: 4,
            guard_families_dropped_as_predicate_use: 2,
            suppressed_families: 0,
            stale_verdict_keys: (0..30)
                .map(|index| format!("shape:stale-{index}"))
                .collect(),
            ambiguous_verdict_keys: Vec::new(),
            ledger: LedgerNote {
                present: true,
                intents: 54,
                holds: 1,
                problems: (0..30)
                    .map(|index| format!("row {index} is unreadable"))
                    .collect(),
                restamps: Vec::new(),
                restamped: false,
            },
        },
    };

    let output = render_markdown(&report, 20, &OutputArgs::default());

    assert!(output.lines().count() <= 180, "{}", output.lines().count());
    assert!(output.contains("module-19"));
    assert!(!output.contains("module-20"));
    assert!(output.contains("| function | file:line | cyc | cog | sloc | cx | churn% | hot |"));
    assert!(output.contains("| hot-19 | src/hot-19.rs:1 | 26 | 29 | 118 | 12.7 | 1.0 | 1.0 |"));
    assert!(!output.contains("hot-20"));
    assert!(output.contains("and 10 more"));
    assert!(output.contains("sites counted per `[[module]]` rule"));
    assert!(output.contains(
        "| rule | upward sites | reviewed (sites, intent) | unreviewed (sites) | unadmitted (sites) |"
    ));
    assert!(output.contains("| src/rule-19 | 11 | cli 10 (keep) | cli::render 1 | — |"));
    assert!(output.contains("module cycles: (crate root re-exports) ↔ harness (2/20 sites)"));
    assert!(output.contains("ledger: 54 admission intents, 1 holds"));
    assert!(output.contains("ledger problem: row 19 is unreadable"));
    assert!(!output.contains("row 20 is unreadable"));
    assert!(output.contains("ledger problems: and 10 more"));
    assert!(!output.contains("src/rule-20"));
    assert!(output.contains("_10 more rules omitted._"));
    assert!(output.contains("stranglers (current/baseline): `legacy_open` src/store 2/3"));
    assert!(output.contains("shape families dropped as std vocabulary: 6"));
    assert!(output.contains("3 below the finding gate"));
    assert!(output.contains("2 as one module's API"));
    assert!(output.contains("guard families dropped as std idiom: 4"));
    assert!(output.contains("2 as predicate use"));
    assert!(output.contains("cx: severity-weighted over-threshold excess"));

    let rendered = render_json(&report, &OutputArgs::default()).unwrap();
    assert_eq!(rendered, include_str!("golden.json"));
    let json: serde_json::Value = serde_json::from_str(&rendered).unwrap();
    assert!(json.get("assemblers_indexed").is_none());
    let hot = &json["hot"][0];
    assert_eq!(
        (&hot["cyclomatic"], &hot["cognitive"], &hot["sloc"]),
        (
            &serde_json::json!(26.0),
            &serde_json::json!(29.0),
            &serde_json::json!(118.0)
        )
    );
}

#[test]
fn probes_join_rank_hot_shapes_guards_and_admitted_debt() {
    let rows = vec![Row {
        module: "store/snapshot".to_owned(),
        code: 3_200,
        esc: 28,
        churn: 4.1,
        flags: vec!["pin", "cx"],
        ..Row::default()
    }];
    let hot = vec![
        Hotspot {
            function: "fold_snapshot".to_owned(),
            path: PathBuf::from("crates/rimz/src/store/snapshot.rs"),
            line: 10,
            cyclomatic: 0.0,
            cognitive: 0.0,
            sloc: 0.0,
            cx: 10.0,
            churn: 7.13,
            hot: 71.3,
        },
        Hotspot {
            function: "apply_delta".to_owned(),
            path: PathBuf::from("crates/rimz/src/store/snapshot/apply.rs"),
            line: 20,
            cyclomatic: 0.0,
            cognitive: 0.0,
            sloc: 0.0,
            cx: 8.0,
            churn: 5.025,
            hot: 40.2,
        },
    ];
    let shapes = vec![
        ShapeFamily {
            finding: true,
            name: "fold".to_owned(),
            members: vec![Member {
                path: PathBuf::from("crates/rimz/src/store/snapshot.rs"),
                line: 10,
                name: "fold_snapshot".to_owned(),
                sloc: 40,
            }],
            files: 1,
            mean_sloc: 40.0,
            sloc_in_play: 40.0,
            score: 40.0,
            siblings: 0,
            role: None,
            provider: None,
        },
        ShapeFamily {
            finding: true,
            name: "apply".to_owned(),
            members: vec![Member {
                path: PathBuf::from("crates/rimz/src/store/snapshot/apply.rs"),
                line: 20,
                name: "apply_delta".to_owned(),
                sloc: 40,
            }],
            files: 2,
            mean_sloc: 40.0,
            sloc_in_play: 80.0,
            score: 80.0,
            siblings: 2,
            role: Some("apply.rs".to_owned()),
            provider: None,
        },
    ];
    let guards = vec![GuardFamily {
        finding: true,
        key: "ready".to_owned(),
        files: 1,
        sites: 3,
        locations: vec![GuardSite {
            path: PathBuf::from("crates/rimz/src/store/snapshot.rs"),
            line: 30,
            kind: "if".to_owned(),
        }],
    }];
    let debt = Debt {
        configured: true,
        rules: vec![DebtRow {
            path: PathBuf::from("crates/rimz/src/store"),
            upward_sites: 200,
            reviewed: vec![ReviewedSites {
                provider: "cli".to_owned(),
                sites: 173,
                intent: "keep".to_owned(),
            }],
            unreviewed: vec![ProviderSites {
                provider: "cli::render".to_owned(),
                sites: 12,
            }],
            unadmitted: vec![ProviderSites {
                provider: "agents".to_owned(),
                sites: 15,
            }],
        }],
        stranglers: Vec::new(),
    };

    let probes = build_probes(
        Path::new("crates/rimz/src"),
        &rows,
        &hot,
        &shapes,
        &guards,
        &debt,
    );

    assert_eq!(probes[0].module, "store/snapshot");
    assert_eq!(probes[0].rank, 1);
    assert_eq!(probes[0].hot.len(), 2);
    assert_eq!(probes[0].shape_families, 2);
    assert_eq!(probes[0].sibling_families, 1);
    assert_eq!(probes[0].guard_families, 1);
    assert_eq!(probes[0].admitted_upward_sites, 185);
    assert_eq!(probes[0].unreviewed_upward_sites, 12);
    assert_eq!(
        probes[0].next,
        "cargo xtask atlas inspect --module store::snapshot --section verdict,callers,heaviest,calls --out /tmp/atlas-store-snapshot.md"
    );
    let mut output = String::new();
    render_probes(&mut output, &probes);
    assert!(output.contains(
        "`store/snapshot` — rank #1 (code 3.2k, esc 28, churn 4.1, flags pin,cx) · hot: fold_snapshot 71.3, apply_delta 40.2 · shapes: 2 families (1 sibling → collapse?) · guards: 1 family · admitted upward: 185 sites (12 unreviewed)"
    ));
}

#[test]
fn held_rows_keep_their_rank_but_leave_the_probes() {
    let rows = vec![
        Row {
            module: "store/snapshot".to_owned(),
            code: 3_200,
            flags: vec![HELD_FLAG],
            ..Row::default()
        },
        Row {
            module: "config".to_owned(),
            code: 2_000,
            flags: vec![REOPEN_FLAG],
            ..Row::default()
        },
    ];

    let probes = build_probes(
        Path::new("crates/rimz/src"),
        &rows,
        &[],
        &[],
        &[],
        &Debt::default(),
    );

    assert_eq!(probes.len(), 1);
    assert_eq!(probes[0].module, "config");
    assert_eq!(
        probes[0].rank, 2,
        "rank is the row's position, not the probe's"
    );
}

#[test]
fn held_rows_are_flagged_from_the_ledger_and_reopen_at_the_commit_count() {
    let root = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(root.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "base",
    ]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::create_dir_all(root.path().join("src/store")).unwrap();
    for step in 0..2 {
        std::fs::write(
            root.path().join("src/store/snapshot.rs"),
            format!("// {step}\n"),
        )
        .unwrap();
        std::fs::write(root.path().join("src/config.rs"), format!("// {step}\n")).unwrap();
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "touch",
        ]);
    }
    // A rebase-merged branch commit: it resolves, but HEAD never reaches it.
    let rewritten = git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit-tree",
        "HEAD^{tree}",
        "-p",
        &base,
        "-m",
        "branch",
    ]);
    let ledger_path = root.path().join(LEDGER_FILE);
    std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
    let committed = format!(
        "## Module verdicts\n\n| module | status | sha | reopen at | note |\n| --- | --- | --- | --- | --- |\n| `store/snapshot` | holds | {base} | 3 | fresh |\n| `config` | holds | {base} | 2 | stale |\n"
    );
    std::fs::write(&ledger_path, &committed).unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-qm",
        "record",
    ]);
    let uncommitted = format!(
        "{committed}| `mux` | holds | 0000000 | 2 | unknown sha |\n| `lsp` | holds | {rewritten} | 30 | off trunk |\n"
    );
    std::fs::write(&ledger_path, &uncommitted).unwrap();
    let ledger = ledger::load(root.path()).unwrap().unwrap();
    assert!(
        ledger.restamps.is_empty(),
        "working-tree-only SHAs cannot resolve"
    );
    let mut rows = ["store/snapshot", "config", "mux", "agents", "lsp"]
        .map(|module| Row {
            module: module.to_owned(),
            ..Row::default()
        })
        .to_vec();
    let mut problems = ledger.problems.clone();

    flag_held_rows(
        root.path(),
        Path::new("src"),
        &ledger,
        &mut rows,
        &mut problems,
    );

    assert_eq!(rows[0].flags, [HELD_FLAG], "2 commits under reopen at 3");
    assert_eq!(rows[1].flags, [REOPEN_FLAG], "2 commits reach reopen at 2");
    assert!(rows[2].flags.is_empty());
    assert!(rows[3].flags.is_empty());
    assert!(
        rows[4].flags.is_empty(),
        "an off-trunk sha leaves lsp unheld"
    );
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].starts_with("`mux` holds at 0000000"));
    assert_eq!(
        problems[1],
        format!("`lsp` holds at {rewritten}: {rewritten} is not an ancestor of HEAD")
    );

    std::fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"atlas-fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-qm",
        "land verdicts",
    ]);
    let landed = git(&["rev-parse", "HEAD"]);
    let short = git(&["rev-parse", "--short=7", "HEAD"]);
    let args = parse_args(&[
        "--path".to_owned(),
        "src/store".to_owned(),
        "--restamp".to_owned(),
        "--json".to_owned(),
        "--section".to_owned(),
        "footer".to_owned(),
    ])
    .unwrap()
    .unwrap();
    assert!(args.restamp);
    let mut facts = Facts::load(root.path(), &args.path).unwrap();
    facts.attach_history().unwrap();
    facts.metrics = Some(super::super::metrics::MetricsReport {
        module_scores: BTreeMap::new(),
        functions: Vec::new(),
    });
    let report = build_report(root.path(), &facts, &args.path, args.by, args.all).unwrap();
    ledger::write_restamps(root.path(), &report.footer.ledger.restamps).unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&render_json(&report, &args.output).unwrap()).unwrap();
    let restamps = json["footer"]["ledger"]["restamps"].as_array().unwrap();
    assert_eq!(restamps.len(), 2);
    assert_eq!(restamps[0]["module"], "mux");
    assert_eq!(restamps[1]["module"], "lsp");
    assert_eq!(
        std::fs::read_to_string(&ledger_path).unwrap(),
        uncommitted
            .replace("0000000", &short)
            .replace(&rewritten, &landed)
    );
    let ledger = ledger::load(root.path()).unwrap().unwrap();
    assert!(ledger.problems.is_empty());
    assert!(ledger.restamps.is_empty());
}

#[test]
fn cycles_count_dependency_sites_in_both_directions() {
    let sources = vec![
        super::super::sources::Source::new(
            "crates/demo/src/a.rs",
            "use crate::b::{one, two};\npub fn back() {}\n",
        ),
        super::super::sources::Source::new(
            "crates/demo/src/b.rs",
            "use crate::a::back;\npub fn one() {}\npub fn two() {}\n",
        ),
    ];
    let syntax = super::super::syntax::analyze_sources(&sources, &BTreeSet::new());
    let cycles = cycles_from_syntax(&syntax.files, Path::new("crates/demo/src"), None);

    assert_eq!(
        cycles,
        [Cycle {
            a: "a".to_owned(),
            b: "b".to_owned(),
            a_to_b: 2,
            b_to_a: 1,
            same_layer: None,
        }]
    );

    let ranks = LayerRanks::new(&[vec!["a".to_owned()], vec!["b".to_owned()]]);
    let cycles = cycles_from_syntax(&syntax.files, Path::new("crates/demo/src"), Some(&ranks));
    assert_eq!(cycles[0].same_layer, Some(false));
}

#[test]
fn survey_parses_json_out_and_sections() {
    let args = [
        "--json",
        "--out",
        "/tmp/atlas-survey.json",
        "--section",
        "rank,guards,assemblers",
        "--by",
        "tc",
        "--all",
        "--indexed",
    ]
    .map(str::to_owned)
    .to_vec();

    let parsed = parse_args(&args).unwrap().unwrap();

    assert!(parsed.output.json);
    assert_eq!(parsed.by, RankBy::TestCode);
    assert!(parsed.all);
    assert!(parsed.indexed);
    assert_eq!(
        parsed.output.out.as_deref(),
        Some(Path::new("/tmp/atlas-survey.json"))
    );
    assert!(parsed.output.wants("rank"));
    assert!(parsed.output.wants("guards"));
    assert!(!parsed.output.wants("shapes"));
}

#[test]
fn survey_accepts_restamp_once() {
    assert!(parse_args(&["--restamp".to_owned()]).is_ok());
    let error = parse_args(&["--restamp".to_owned(), "--restamp".to_owned()]).unwrap_err();
    assert!(error.to_string().contains("may only be passed once"));
}

#[test]
fn ledger_restamp_footer_is_bounded_and_names_the_write_action() {
    let mut note = LedgerNote {
        present: true,
        restamps: ["demo", "other"]
            .map(|module| ledger::Restamp {
                module: module.to_owned(),
                from: "deadbeef0".to_owned(),
                to: "123456789".to_owned(),
                line: 1,
            })
            .to_vec(),
        ..LedgerNote::default()
    };
    let mut output = String::new();
    render_ledger_note(&mut output, &note, 1);
    assert!(output.contains("ledger restamp: `demo` deadbeef0 -> 123456789"));
    assert!(!output.contains("ledger restamp: `other`"));
    assert!(output.contains("ledger restamps: and 1 more"));
    assert!(output.contains("`cargo xtask atlas survey --restamp` writes them"));
    note.restamped = true;
    output.clear();
    render_ledger_note(&mut output, &note, 1);
    assert!(output.contains(&format!(
        "ledger restamps: wrote 2 sha cells to {LEDGER_FILE}"
    )));
}

#[test]
fn survey_rejects_unknown_sections() {
    let args = ["--section", "rank,unknown"].map(str::to_owned).to_vec();

    let error = parse_args(&args).unwrap_err().to_string();

    assert!(error.contains("unknown section(s) unknown"));
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn ledger_rows_are_spelled_crate_relative_whatever_the_scope() {
    for (scope, row, key) in [
        ("crates/rimz/src", "cli/remote", "cli/remote"),
        ("crates/rimz/src", "(root)", "(root)"),
        ("crates/rimz/src/cli", "remote", "cli/remote"),
        ("crates/rimz/src/cli", "(root)", "cli/(root)"),
        (
            "crates/rimz/src/cli",
            "agents_cmd/(root)",
            "cli/agents_cmd/(root)",
        ),
        ("crates/rimz/src/lsp", "(root)", "lsp/(root)"),
        ("crates/rimz/src/cli/remote.rs", "remote", "cli/remote"),
        ("crates/rimz/src/lib.rs", "(root)", "(root)"),
        ("src", "store/snapshot", "store/snapshot"),
    ] {
        assert_eq!(ledger_row(Path::new(scope), row), key, "{scope} {row}");
    }
}

#[test]
fn scoped_rows_read_the_ledger_row_of_their_crate_relative_spelling() {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "-q"]);
    std::fs::create_dir_all(root.path().join("crates/demo/src/cli")).unwrap();
    std::fs::write(root.path().join("crates/demo/src/cli/remote.rs"), "\n").unwrap();
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-qm", "base"]);
    let base = git(root.path(), &["rev-parse", "HEAD"]);
    let ledger_path = root.path().join(LEDGER_FILE);
    std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
    let flags = |ledger_row: &str| {
        std::fs::write(
            &ledger_path,
            format!(
                "## Module verdicts\n\n| module | status | sha | reopen at | note |\n| --- | --- | --- | --- | --- |\n| `{ledger_row}` | holds | {base} | 5 | reviewed |\n"
            ),
        )
        .unwrap();
        let ledger = ledger::load(root.path()).unwrap().unwrap();
        let mut rows = vec![Row {
            module: "remote".to_owned(),
            ..Row::default()
        }];
        let mut problems = Vec::new();
        flag_held_rows(
            root.path(),
            Path::new("crates/demo/src/cli"),
            &ledger,
            &mut rows,
            &mut problems,
        );
        assert!(problems.is_empty(), "{problems:?}");
        rows.remove(0).flags
    };

    assert!(
        flags("remote").is_empty(),
        "the library `remote` row does not hold `cli/remote`"
    );
    assert_eq!(flags("cli/remote"), [HELD_FLAG]);
}

#[test]
fn stale_verdict_keys_are_judged_crate_wide_whatever_the_scope() {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "-q"]);
    let caller = |name: &str| {
        format!(
            "fn {name}(s: &crate::store::S) {{\n    if s.phase == crate::store::Phase::Ready {{}}\n}}\n"
        )
    };
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n".to_owned(),
        ),
        (
            "src/lib.rs",
            "mod store;\nmod outside;\nmod inside;\n".to_owned(),
        ),
        (
            "src/store.rs",
            "#[derive(PartialEq)]\npub enum Phase { Ready }\npub struct S { pub phase: Phase }\n"
                .to_owned(),
        ),
        ("src/outside/a.rs", caller("a")),
        ("src/outside/b.rs", caller("b")),
        ("src/outside/c.rs", caller("c")),
        (
            "src/outside/cmd.rs",
            "fn run_private() -> usize { 1 }\n".to_owned(),
        ),
        ("src/inside/mod.rs", "pub fn quiet() {}\n".to_owned()),
    ];
    for (path, text) in &files {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-qm", "fixture"]);
    let scope = Path::new("src/inside");
    let mut facts = Facts::load(root.path(), scope).unwrap();
    facts.attach_history().unwrap();
    facts.metrics = Some(super::super::metrics::MetricsReport {
        module_scores: BTreeMap::new(),
        functions: Vec::new(),
    });
    let outside = detect::guard_families(&facts, Path::new("."))
        .0
        .into_iter()
        .filter(|family| family.finding)
        .collect::<Vec<_>>();
    assert_eq!(outside.len(), 1, "{outside:?}");
    assert!(
        detect::guard_families(&facts, scope)
            .0
            .into_iter()
            .filter(|family| family.finding)
            .collect::<Vec<_>>()
            .is_empty(),
        "the family lives only outside the scope"
    );
    let verdict = |kind: &str, key: &str| {
        format!("[[verdict]]\nkind = \"{kind}\"\nkey = '{key}'\nreason = \"probe\"\n\n")
    };
    std::fs::write(
        root.path().join(TARGET_FILE),
        format!(
            "version = 5\nlayers = []\n\n{}{}{}{}",
            verdict("guard", &outside[0].key),
            verdict("guard", "gone.phase==Phase::Ready"),
            verdict("item", "outside::cmd::run_private"),
            verdict("item", "outside::cmd::gone"),
        ),
    )
    .unwrap();

    let report = build_report(root.path(), &facts, scope, RankBy::default(), false).unwrap();

    assert_eq!(
        report.footer.stale_verdict_keys,
        ["guard:gone.phase==Phase::Ready", "item:outside::cmd::gone"]
    );
    let output = render_markdown(&report, 20, &OutputArgs::default());
    assert!(
        output.contains(
            "stale verdict keys: guard:gone.phase==Phase::Ready, item:outside::cmd::gone"
        )
    );
    let json: serde_json::Value =
        serde_json::from_str(&render_json(&report, &OutputArgs::default()).unwrap()).unwrap();
    assert_eq!(
        json["footer"]["stale_verdict_keys"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn scoped_assemblers_count_modules_outside_the_scope_by_top_module() {
    let report = super::super::syntax::analyze_sources(
        &[Source::new(
            "crates/demo/src/cli/exec.rs",
            "use crate::harness::launch;\nuse crate::store::open;\nuse crate::agents::catalog;\nfn run_exec() {\n    launch::start();\n    open();\n    catalog::load();\n    super::render::table();\n    self::helper();\n}\nfn inside_only() { super::render::table(); super::room::open(); self::helper(); }\nfn helper() {}\n",
        )],
        &BTreeSet::new(),
    );
    let known = [
        "cli",
        "cli::exec",
        "cli::render",
        "cli::room",
        "harness",
        "harness::launch",
        "store",
        "agents",
        "agents::catalog",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<BTreeSet<_>>();

    let rows = assemblers(
        &report.files,
        &known,
        &BTreeSet::new(),
        Path::new("crates/demo/src/cli"),
    );

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].function, "run_exec");
    assert_eq!(
        rows[0]
            .providers
            .iter()
            .map(|provider| (provider.provider.as_str(), provider.sites))
            .collect::<Vec<_>>(),
        [
            ("agents", 1),
            ("cli/render", 1),
            ("harness", 1),
            ("store", 1)
        ]
    );
    let mut output = String::new();
    let mut report = Report {
        path: PathBuf::from("crates/demo/src/cli"),
        probes: Vec::new(),
        rank: Rank {
            rows: Vec::new(),
            totals: Totals::default(),
        },
        hot: Vec::new(),
        assemblers: rows,
        assemblers_indexed: false,
        debt: Debt::default(),
        cycles: Vec::new(),
        shapes: Vec::new(),
        guards: Vec::new(),
        footer: Footer::default(),
    };
    output.push_str(&render_markdown(
        &report,
        20,
        &parse_args(&["--section".to_owned(), "assemblers".to_owned()])
            .unwrap()
            .unwrap()
            .output,
    ));
    assert!(output.contains("1 functions call into 3+ modules (syntax-resolved"));
    report.assemblers_indexed = true;
    let args = parse_args(&["--section", "assemblers"].map(String::from))
        .unwrap()
        .unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&render_json(&report, &args.output).unwrap()).unwrap();
    assert_eq!(json["assemblers_indexed"], true);
    assert!(
        render_markdown(&report, 20, &args.output)
            .contains("index-resolved references, owner-folded")
    );
    let args = parse_args(&["--section", "footer"].map(String::from))
        .unwrap()
        .unwrap();
    let json: serde_json::Value =
        serde_json::from_str(&render_json(&report, &args.output).unwrap()).unwrap();
    assert!(json.get("assemblers_indexed").is_none());
}

#[test]
fn indexed_assemblers_resolve_methods_fold_owners_and_filter_sites() {
    use super::super::references::FnRef;
    use super::super::sources::SourceKind;

    let syntax = super::super::syntax::analyze_sources(
        &[
            Source::new(
                "crates/demo/src/cli/exec.rs",
                "fn run() { a.first(); a.second(); b.open(); c.load(); d.render(); }\nfn filtered() {}",
            ),
            Source::new(
                "crates/demo/src/agents/catalog.rs",
                "pub struct A;\nimpl A {\n pub fn first(&self) {}\n pub fn second(&self) {}\n}\npub type Alias = A;",
            ),
            Source::new("crates/demo/src/store.rs", "pub fn open() {}"),
            Source::new("crates/demo/src/harness/launch.rs", "pub fn load() {}"),
            Source::new("crates/demo/src/cli/render.rs", "pub fn render() {}"),
            Source::new("crates/demo/src/lib.rs", "pub fn root() {}"),
        ],
        &BTreeSet::new(),
    );
    let files = &syntax.files;
    let caller = &files[0];
    let known = files.iter().map(|file| file.module_path.clone()).collect();
    let edge = |file: usize, name: &str| {
        let item = files[file]
            .pub_items
            .iter()
            .find(|item| item.name == name)
            .unwrap();
        Edge {
            from_path: caller.path.clone(),
            to_path: files[file].path.clone(),
            from: caller.module_path.clone(),
            from_line: 1,
            from_fn: Some(FnRef {
                label: "run".into(),
                line: 1,
            }),
            to: item.module.clone(),
            to_line: item.line,
            item: name.into(),
            site_kind: SourceKind::Production,
            cross_target: false,
        }
    };
    let mut edges = vec![
        edge(1, "first"),
        edge(1, "second"),
        edge(2, "open"),
        edge(3, "load"),
        edge(4, "render"),
        edge(5, "root"),
    ];
    // Inline providers share their nearest file-module row.
    edges[0].to.push_str("::inline");
    let mut own = edges[0].clone();
    own.to = caller.module_path.clone();
    edges.push(own);
    for file in [1, 2, 3] {
        let mut test = edge(file, ["", "first", "open", "load"][file]);
        test.from_fn = Some(FnRef {
            label: "filtered".into(),
            line: 2,
        });
        test.site_kind = SourceKind::Test;
        edges.push(test.clone());
        test.site_kind = SourceKind::TestSupport;
        edges.push(test);
    }
    for (file, name) in [(2, "open"), (3, "load")] {
        let mut production = edge(file, name);
        production.from_fn = Some(FnRef {
            label: "filtered".into(),
            line: 2,
        });
        edges.push(production);
    }
    let mut alias = edge(1, "Alias");
    alias.from_fn = Some(FnRef {
        label: "filtered".into(),
        line: 2,
    });
    edges.push(alias);
    let outside = edges[..6]
        .iter()
        .cloned()
        .map(|mut edge| {
            edge.from_path = "crates/demo/src/outside.rs".into();
            edge
        })
        .collect::<Vec<_>>();
    edges.extend(outside);
    let mut no_function = edge(2, "open");
    no_function.from_fn = None;
    edges.push(no_function);
    let scope = Path::new("crates/demo/src/cli");
    assert!(assemblers(files, &known, &BTreeSet::new(), scope).is_empty());
    let rows = indexed_assemblers(&edges, files, &known, scope);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (&*rows[0].function, &rows[0].path, rows[0].line),
        ("run", &caller.path, 1)
    );
    assert_eq!(rows[0].callees, 5);
    assert_eq!(
        rows[0]
            .providers
            .iter()
            .map(|provider| (provider.provider.as_str(), provider.sites))
            .collect::<Vec<_>>(),
        [
            ("(root)", 1),
            ("agents", 1),
            ("cli/render", 1),
            ("harness", 1),
            ("store", 1)
        ]
    );
    let root_edges = edges[..6]
        .iter()
        .cloned()
        .map(|mut edge| {
            edge.from_path = files[5].path.clone();
            edge.from = files[5].module_path.clone();
            edge.from_fn = Some(FnRef {
                label: "root".into(),
                line: 1,
            });
            edge
        })
        .collect::<Vec<_>>();
    let rows = indexed_assemblers(&root_edges, files, &known, Path::new("crates/demo/src"));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].providers.len(), 4);
    assert!(
        rows[0]
            .providers
            .iter()
            .all(|provider| provider.provider != "(root)")
    );
}

#[test]
fn scoped_assemblers_keep_a_scope_row_apart_from_the_library_module_of_its_name() {
    let report = super::super::syntax::analyze_sources(
        &[Source::new(
            "crates/demo/src/cli/reset.rs",
            "use crate::room::Room;\nfn run() {\n    Room::open();\n    super::room::prompt();\n    crate::store::open();\n}\n",
        )],
        &BTreeSet::new(),
    );
    let known = ["cli", "cli::reset", "cli::room", "room", "store"]
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();

    let rows = assemblers(
        &report.files,
        &known,
        &BTreeSet::new(),
        Path::new("crates/demo/src/cli"),
    );

    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0]
            .providers
            .iter()
            .map(|provider| (provider.provider.as_str(), provider.sites))
            .collect::<Vec<_>>(),
        [("cli/room", 1), ("room", 1), ("store", 1)]
    );
}

#[test]
fn assemblers_resolve_callees_qualified_by_a_workspace_crate_name() {
    let report = super::super::syntax::analyze_sources(
        &[Source::new(
            "crates/demo/src/cli/exec.rs",
            "fn run_exec() {\n    demo::harness::launch::compile();\n    demo::store::run::RunRecord::load();\n    demo::agents::list();\n    demo::Store::open();\n    other::harness::start();\n}\n",
        )],
        &BTreeSet::from(["demo".to_owned()]),
    );
    let known = [
        "cli",
        "cli::exec",
        "harness",
        "harness::launch",
        "store",
        "store::run",
        "agents",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<BTreeSet<_>>();
    let wiring = |crate_names: &BTreeSet<String>, scope: &str| {
        assemblers(&report.files, &known, crate_names, Path::new(scope))
            .into_iter()
            .map(|row| {
                row.providers
                    .into_iter()
                    .map(|provider| (provider.provider, provider.sites))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    // The library root reads `(root)` whatever the scope: a scoped run
    // spells its own root `cli/(root)`, so the two never merge.
    let expected = [
        ("(root)".to_owned(), 1),
        ("agents".to_owned(), 1),
        ("harness".to_owned(), 1),
        ("store".to_owned(), 1),
    ];

    let crate_names = BTreeSet::from(["demo".to_owned()]);
    assert_eq!(
        wiring(&crate_names, "crates/demo/src/cli"),
        [expected.to_vec()]
    );
    assert_eq!(wiring(&crate_names, "crates/demo/src"), [expected.to_vec()]);
    assert!(wiring(&BTreeSet::new(), "crates/demo/src/cli").is_empty());
}

#[test]
fn stale_item_keys_resolve_private_items_owner_keys_and_child_module_methods() {
    let root = tempfile::tempdir().unwrap();
    for (path, text) in [
        (
            "Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "src/lib.rs",
            "mod disk;\nmod lsp;\nmod mux;\nmod sidebar;\n",
        ),
        ("src/disk.rs", "mod usage;\n"),
        (
            "src/disk/usage.rs",
            "struct FileIdentity {\n    dev: u64,\n}\nenum RequiredDecision {\n    Run,\n}\n",
        ),
        (
            "src/sidebar/mod.rs",
            "trait SidebarMux {}\nstruct Shared {}\n",
        ),
        ("src/sidebar/view.rs", "pub struct Shared;\n"),
        ("src/lsp.rs", "mod check;\n"),
        (
            "src/lsp/check.rs",
            "pub struct Report;\nimpl Report {\n    pub fn render(&self) {}\n}\n",
        ),
        ("src/mux.rs", "mod zellij;\n"),
        ("src/mux/zellij.rs", "mod presence;\n"),
        (
            "src/mux/zellij/presence.rs",
            "pub struct Zellij;\nimpl Zellij {\n    pub fn converge_presence_plugin_for(&self) {}\n}\n",
        ),
    ] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let facts = Facts::load(root.path(), Path::new("src")).unwrap();
    let verdict = |key: &str| super::super::target::Verdict {
        kind: VerdictKind::Item,
        key: key.to_owned(),
        reason: "probe".to_owned(),
    };
    let target = Target {
        version: 5,
        layers: Vec::new(),
        modules: Vec::new(),
        strangler: Vec::new(),
        verdicts: [
            "disk::usage::FileIdentity",
            "disk::usage::RequiredDecision",
            "sidebar::SidebarMux",
            "sidebar::Shared",
            "lsp::check::Report::render",
            "lsp::check::render",
            "lsp::check::Other::render",
            "mux::zellij::converge_presence_plugin_for",
            "mux::zellij::converge_gone",
            "disk::usage::Gone",
        ]
        .map(verdict)
        .to_vec(),
    };

    let check = verdict_key_check(&target, &facts, false);
    assert_eq!(
        check.stale,
        [
            "item:disk::usage::Gone",
            "item:lsp::check::Other::render",
            "item:mux::zellij::converge_gone",
        ]
    );
    assert!(check.ambiguous.is_empty(), "{:?}", check.ambiguous);
}

#[test]
fn root_rows_count_the_commits_of_the_root_file_they_head() {
    let root = tempfile::tempdir().unwrap();
    for path in [
        "crates/demo/src/lib.rs",
        "crates/demo/src/main.rs",
        "crates/demo/src/cli/mod.rs",
        "crates/demo/src/mux.rs",
        "crates/demo/src/mux/zellij.rs",
    ] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "\n").unwrap();
    }
    let paths = |scope: &str, row: &str| {
        row_history_paths(root.path(), Path::new(scope), row)
            .into_iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
    };

    assert_eq!(
        paths("crates/demo/src/cli", "(root)"),
        ["crates/demo/src/cli/mod.rs"]
    );
    assert_eq!(
        paths("crates/demo/src/mux", "(root)"),
        ["crates/demo/src/mux.rs"]
    );
    assert_eq!(
        paths("crates/demo/src", "(root)"),
        ["crates/demo/src/lib.rs", "crates/demo/src/main.rs"]
    );
    assert_eq!(
        paths("crates/demo/src", "cli/(root)"),
        ["crates/demo/src/cli/mod.rs"]
    );
    assert_eq!(
        paths("crates/demo/src", "cli/remote"),
        [
            "crates/demo/src/cli/remote",
            "crates/demo/src/cli/remote.rs"
        ]
    );

    // The decision the path feeds: a scoped `(root)` hold reopens once its
    // root file's commits reach the count.
    git(root.path(), &["init", "-q"]);
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-qm", "base"]);
    let base = git(root.path(), &["rev-parse", "HEAD"]);
    for step in 0..2 {
        std::fs::write(
            root.path().join("crates/demo/src/cli/mod.rs"),
            format!("// {step}\n"),
        )
        .unwrap();
        git(root.path(), &["commit", "-qam", "touch cli root"]);
    }
    let ledger_path = root.path().join(LEDGER_FILE);
    std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
    std::fs::write(
        &ledger_path,
        format!(
            "## Module verdicts\n\n| module | status | sha | reopen at | note |\n| --- | --- | --- | --- | --- |\n| `cli/(root)` | holds | {base} | 2 | reviewed |\n"
        ),
    )
    .unwrap();
    let ledger = ledger::load(root.path()).unwrap().unwrap();
    let mut rows = vec![Row {
        module: "(root)".to_owned(),
        ..Row::default()
    }];
    let mut problems = Vec::new();

    flag_held_rows(
        root.path(),
        Path::new("crates/demo/src/cli"),
        &ledger,
        &mut rows,
        &mut problems,
    );

    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(rows[0].flags, [REOPEN_FLAG]);
}

#[test]
fn ambiguous_verdict_keys_are_reported_beside_stale_ones() {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "-q"]);
    for (path, text) in [
        (
            "Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        ),
        ("src/lib.rs", "mod store;\n"),
        (
            "src/store.rs",
            "pub struct Left;\npub struct Right;\nimpl Left {\n    /// Opens.\n    pub fn open() {}\n}\nimpl Right {\n    pub fn open() {}\n}\n",
        ),
    ] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-qm", "fixture"]);
    let verdict = |kind: &str, key: &str| {
        format!("[[verdict]]\nkind = \"{kind}\"\nkey = '{key}'\nreason = \"probe\"\n\n")
    };
    std::fs::write(
        root.path().join(TARGET_FILE),
        format!(
            "version = 5\nlayers = []\n\n{}{}",
            verdict("item", "store::open"),
            verdict("item", "store::Left::open"),
        ),
    )
    .unwrap();
    let mut facts = Facts::load(root.path(), Path::new("src")).unwrap();
    facts.attach_history().unwrap();
    facts.metrics = Some(super::super::metrics::MetricsReport {
        module_scores: BTreeMap::new(),
        functions: Vec::new(),
    });

    let report = build_report(
        root.path(),
        &facts,
        Path::new("src"),
        RankBy::default(),
        false,
    )
    .unwrap();

    assert!(
        report.footer.stale_verdict_keys.is_empty(),
        "{:?}",
        report.footer.stale_verdict_keys
    );
    assert_eq!(
        report.footer.ambiguous_verdict_keys.len(),
        1,
        "{:?}",
        report.footer.ambiguous_verdict_keys
    );
    assert!(
        report.footer.ambiguous_verdict_keys[0].starts_with(
            "item:store::open — ambiguous: 2 visible items named open: src/store.rs:5 (owner Left), src/store.rs:8 (owner Right)"
        ),
        "{:?}",
        report.footer.ambiguous_verdict_keys
    );
    let output = render_markdown(&report, 20, &OutputArgs::default());
    assert!(output.contains("stale verdict keys: none\nambiguous verdict keys: item:store::open"));
    let json: serde_json::Value =
        serde_json::from_str(&render_json(&report, &OutputArgs::default()).unwrap()).unwrap();
    assert_eq!(
        json["footer"]["ambiguous_verdict_keys"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let mut clean = report;
    clean.footer.ambiguous_verdict_keys.clear();
    let output = render_markdown(&clean, 20, &OutputArgs::default());
    assert!(output.contains("stale verdict keys: none\nambiguous verdict keys: none"));
    clean
        .footer
        .stale_verdict_keys
        .push("item:store::gone".to_owned());
    let output = render_markdown(&clean, 20, &OutputArgs::default());
    assert!(
        !output.contains("ambiguous verdict keys"),
        "a clean ambiguous line prints only beside a `none` stale line"
    );
}

#[test]
fn shape_keys_one_view_forms_several_families_under_are_collisions() {
    let family = |name: &str, path: &str| ShapeFamily {
        finding: true,
        name: name.to_owned(),
        members: vec![Member {
            path: PathBuf::from(path),
            line: 3,
            name: "load".to_owned(),
            sloc: 20,
        }],
        files: 1,
        mean_sloc: 20.0,
        sloc_in_play: 20.0,
        score: 1.0,
        siblings: 0,
        role: None,
        provider: None,
    };

    let collisions = shape_collisions_in(&[
        family("load+parse", "src/a.rs"),
        family("load+parse", "src/b.rs"),
        family("walk", "src/c.rs"),
    ]);

    assert_eq!(
        collisions.into_iter().collect::<Vec<_>>(),
        [(
            "load+parse".to_owned(),
            vec![
                "src/a.rs:3 (load)".to_owned(),
                "src/b.rs:3 (load)".to_owned()
            ]
        )]
    );
}

#[test]
fn survey_needs_metrics_only_for_probes_rank_and_hot() {
    let check = |args: &[&str]| {
        let raw = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        needs_metrics(&parse_args(&raw).unwrap().unwrap().output)
    };
    assert!(check(&[]));
    assert!(check(&["--section", "probes"]));
    assert!(check(&["--section", "rank"]));
    assert!(check(&["--section", "hot"]));
    assert!(check(&["--section", "footer,rank"]));
    for section in [
        "assemblers",
        "debt",
        "shapes",
        "guards",
        "footer",
        "assemblers,debt,shapes,guards,footer",
    ] {
        assert!(!check(&["--section", section]), "--section {section}");
    }
}

#[test]
fn survey_non_metric_sections_build_and_render_identically_without_metrics() {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "-q"]);
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    std::fs::write(
        root.path().join("src/lib.rs"),
        "mod store;\nmod mux;\nmod lsp;\n",
    )
    .unwrap();
    std::fs::write(root.path().join("src/store.rs"), "pub fn open() {}\n").unwrap();
    // `mux` and `lsp` tie on every rank key but `cx`, so their rank order differs with metrics.
    std::fs::write(root.path().join("src/mux.rs"), "pub fn send() {}\n").unwrap();
    std::fs::write(root.path().join("src/lsp.rs"), "pub fn call() {}\n").unwrap();
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-qm", "base"]);
    let base = git(root.path(), &["rev-parse", "HEAD"]);
    let ledger_path = root.path().join(LEDGER_FILE);
    std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
    std::fs::write(
        &ledger_path,
        format!(
            "## Module verdicts\n\n| module | status | sha | reopen at | note |\n| --- | --- | --- | --- | --- |\n| `store` | holds | {base} | 5 | reviewed |\n| `mux` | holds | 0000000 | 2 | unknown sha |\n| `lsp` | holds | 1111111 | 2 | unknown sha |\n"
        ),
    )
    .unwrap();

    let mut without_metrics = Facts::load(root.path(), Path::new("src")).unwrap();
    without_metrics.attach_history().unwrap();
    assert!(without_metrics.metrics.is_none());

    let mut with_metrics = Facts::load(root.path(), Path::new("src")).unwrap();
    with_metrics.attach_history().unwrap();
    with_metrics.metrics = Some(super::super::metrics::MetricsReport {
        module_scores: BTreeMap::from([("store".to_owned(), 12.5), ("mux".to_owned(), 4.0)]),
        functions: vec![super::super::metrics::FunctionMetric {
            module: "store".to_owned(),
            path: PathBuf::from("src/store.rs"),
            name: "open".to_owned(),
            line: 1,
            cyclomatic: 20.0,
            cognitive: 30.0,
            sloc: 80.0,
            score: 12.5,
        }],
    });

    let report_without = build_report(
        root.path(),
        &without_metrics,
        Path::new("src"),
        RankBy::default(),
        false,
    )
    .unwrap();
    let report_with = build_report(
        root.path(),
        &with_metrics,
        Path::new("src"),
        RankBy::default(),
        false,
    )
    .unwrap();

    assert!(
        report_without
            .footer
            .ledger
            .problems
            .iter()
            .any(|problem| problem.starts_with("`mux` holds at 0000000")),
        "{:?}",
        report_without.footer.ledger.problems
    );
    assert_eq!(report_without.footer.ledger.problems.len(), 2);
    assert_ne!(
        report_without
            .rank
            .rows
            .iter()
            .map(|row| &row.module)
            .collect::<Vec<_>>(),
        report_with
            .rank
            .rows
            .iter()
            .map(|row| &row.module)
            .collect::<Vec<_>>(),
        "the fixture must rank differently with metrics"
    );
    assert!(report_without.hot.is_empty());

    for sections in ["footer", "assemblers,debt,shapes,guards,footer"] {
        let output_args = parse_args(&["--section".to_owned(), sections.to_owned()])
            .unwrap()
            .unwrap()
            .output;
        assert_eq!(
            render_markdown(&report_without, 20, &output_args),
            render_markdown(&report_with, 20, &output_args),
            "markdown differed for --section {sections}"
        );
        assert_eq!(
            render_json(&report_without, &output_args).unwrap(),
            render_json(&report_with, &output_args).unwrap(),
            "json differed for --section {sections}"
        );
    }
}

#[test]
fn survey_run_skips_metrics_for_non_metric_sections() {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "-q"]);
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    // Only a test file exists under `src`, so `metrics::analyze` fails even when
    // `rust-code-analysis-cli` is installed ("no tracked Rust files") and fails
    // on missing prerequisite when it is not.
    std::fs::write(root.path().join("src/tests.rs"), "#[test] fn ok() {}\n").unwrap();
    git(root.path(), &["add", "."]);
    git(root.path(), &["commit", "-qm", "tests only"]);

    let out = tempfile::tempdir().unwrap();
    let footer_out = out.path().join("footer.md");
    run(
        root.path(),
        &[
            "--path",
            "src",
            "--section",
            "footer",
            "--out",
            footer_out.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .unwrap();
    let rendered = std::fs::read_to_string(&footer_out).unwrap();
    assert!(rendered.contains("## Footer"), "{rendered}");

    let rank_out = out.path().join("rank.md");
    assert!(
        run(
            root.path(),
            &[
                "--path",
                "src",
                "--section",
                "rank",
                "--out",
                rank_out.to_str().unwrap(),
            ]
            .map(String::from),
        )
        .is_err()
    );
}
