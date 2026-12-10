use std::collections::BTreeSet;
use std::fs;

use super::super::references::{FnRef, ItemKey, ItemRefs, References};
use super::super::sources::{Source, SourceKind};
use super::*;

#[test]
fn diff_flag_errors_are_stable() {
    let cases: &[(&[&str], String)] = &[
        (&["--base"], "atlas diff --base requires a value".to_owned()),
        (
            &["--base", "HEAD", "--base", "HEAD"],
            "atlas diff --base may only be passed once".to_owned(),
        ),
        (
            &["--top", "3", "--top", "4"],
            "atlas diff --top may only be passed once".to_owned(),
        ),
        (
            &["--top", "0"],
            "atlas diff --top must be greater than zero".to_owned(),
        ),
        (
            &["--top", "x"],
            "atlas diff --top requires a positive integer".to_owned(),
        ),
        (
            &["--top", "3", "--top", "0"],
            "atlas diff --top must be greater than zero".to_owned(),
        ),
        (
            &["--base", "HEAD", "--base", ""],
            "atlas diff --base requires a non-empty revision".to_owned(),
        ),
        (
            &["--base", "HEAD", "--path", "src", "--expect", "pass.toml"],
            "atlas diff accepts either --base with --path, or --expect, not both".to_owned(),
        ),
        (
            &["--wat"],
            format!(
                "unknown atlas diff flag `--wat`\n\n{USAGE}\n\n{}",
                output::USAGE
            ),
        ),
        (
            &["--json", "--json"],
            "atlas diff --json may only be passed once".to_owned(),
        ),
        (&["--out"], "atlas diff --out requires a value".to_owned()),
        (
            &["--out", "report.json", "--out", "report.json"],
            "atlas diff --out may only be passed once".to_owned(),
        ),
        (
            &["--out", "report.json", "--out", ""],
            "atlas diff --out requires a non-empty path".to_owned(),
        ),
        (
            &["--section"],
            "atlas diff --section requires a value".to_owned(),
        ),
        (
            &["--section", "totals", "--section", "x"],
            "atlas diff --section may only be passed once".to_owned(),
        ),
        (
            &["--section", ","],
            "atlas diff --section requires at least one section name".to_owned(),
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
}

fn diff_report_fixture() -> Report {
    let surface_item = |name: &str| SurfaceItem {
        scope: "src".into(),
        id: ItemId {
            module: "a".to_owned(),
            kind: "function".to_owned(),
            name: name.to_owned(),
        },
        path: "src/a.rs".into(),
        line: 1,
    };
    let dependencies = Dependencies {
        base_counts: BTreeMap::from([("downward", 1), ("internal", 0), ("upward", 0)]),
        current_counts: BTreeMap::from([("downward", 2), ("internal", 0), ("upward", 0)]),
        changes: DependencyChanges {
            added: vec![DependencySite {
                key: DependencyKey {
                    from: "a".to_owned(),
                    to: "outside".to_owned(),
                    path: "src/a.rs".into(),
                    item: "open".to_owned(),
                    spelling: Spelling::Use,
                },
                line: 2,
                direction: "downward",
                crossing: true,
            }],
            removed: Vec::new(),
        },
    };
    let (totals, surface, internal) = report_sections(
        value_delta(10, 7),
        value_delta(2, 3),
        value_delta(2, 1),
        vec![BoundarySurface {
            scope: "src".into(),
            items: vec![surface_item("old")],
        }],
        vec![BoundarySurface {
            scope: "src".into(),
            items: vec![surface_item("new"), surface_item("other")],
        }],
        &dependencies,
    );
    Report {
        base: "base".to_owned(),
        paths: vec!["src".into()],
        totals,
        surface,
        dependencies,
        internal,
        interface: Some(vec![InterfaceRow {
            from: "a".to_owned(),
            to: "outside".to_owned(),
            base: 1,
            current: 2,
            base_heaviest: None,
            current_heaviest: Some("a::f".to_owned()),
            moved: true,
        }]),
        files: Files {
            inside: vec!["src/a.rs".into()],
            outside: vec!["README.md".into()],
            enforcing: true,
        },
        evidence: Evidence {
            base_parse_failures: Vec::new(),
            current_parse_failures: vec!["src/a.rs".into()],
            newly_unresolved: Some(Vec::new()),
        },
        expectations: vec![ExpectationRow {
            assertion: "production".to_owned(),
            landed: true,
            detail: "-3".to_owned(),
        }],
    }
}

#[test]
fn diff_sections_preserve_count_surface_and_internal_rules() {
    let report = diff_report_fixture();
    let counts = &report.totals.dependency_sites;
    assert_eq!(
        counts.keys().copied().collect::<Vec<_>>(),
        ["downward", "internal"]
    );
    assert_eq!(counts["downward"].base, 1);
    assert_eq!(counts["downward"].current, 2);
    assert_eq!(counts["downward"].delta, 1);
    assert_eq!(counts["internal"].base, 0);
    assert_eq!(counts["internal"].current, 0);
    assert_eq!(counts["internal"].delta, 0);
    let escaping = &report.totals.escaping_surface[0];
    assert_eq!(escaping.scope, Path::new("src"));
    assert_eq!(escaping.value.base, 1);
    assert_eq!(escaping.value.current, 2);
    assert_eq!(escaping.value.delta, 1);
    assert_eq!(report.surface.added.len(), 2);
    assert_eq!(report.surface.added[0].id.name, "new");
    assert_eq!(report.surface.added[1].id.name, "other");
    assert_eq!(report.surface.removed.len(), 1);
    assert_eq!(report.surface.removed[0].id.name, "old");
    assert!(report.internal.added.is_empty());
    assert!(report.internal.removed.is_empty());

    let mut base = report.surface.base;
    base.insert(
        0,
        BoundarySurface {
            scope: "other".into(),
            items: Vec::new(),
        },
    );
    let mut current = report.surface.current;
    current.push(BoundarySurface {
        scope: "new".into(),
        items: Vec::new(),
    });
    let mut dependencies = report.dependencies;
    let mut internal_site = dependencies.changes.added[0].clone();
    internal_site.crossing = false;
    dependencies.changes.added.push(internal_site.clone());
    dependencies.changes.removed =
        vec![dependencies.changes.added[0].clone(), internal_site.clone()];
    let (totals, _, internal) = report_sections(
        report.totals.production,
        report.totals.tests,
        report.totals.rust_files,
        base,
        current,
        &dependencies,
    );
    assert_eq!(totals.escaping_surface[0].value.base, 1);
    assert_eq!(totals.escaping_surface[1].value.base, 0);
    for sites in [&internal.added, &internal.removed] {
        assert_eq!(sites.len(), 1);
        assert!(!sites[0].crossing);
        assert_eq!(sites[0].key, internal_site.key);
    }
}

#[test]
fn diff_json_is_stable() {
    let report = diff_report_fixture();
    for (section, expected) in [
        (None, include_str!("golden-all.json")),
        (
            Some("internal"),
            "{\n  \"internal\": {\n    \"added\": [],\n    \"removed\": []\n  }\n}\n",
        ),
        (Some("totals"), include_str!("golden-totals.json")),
    ] {
        let mut raw = vec!["--expect".to_owned(), "pass.toml".to_owned()];
        if let Some(section) = section {
            raw.extend(["--section".to_owned(), section.to_owned()]);
        }
        let args = parse_args(&raw).unwrap().unwrap();
        let rendered = render_json(&report, &args.output).unwrap();
        assert_eq!(rendered, expected);
    }
}

#[test]
fn diff_args_require_base_and_path_or_expect() {
    assert!(parse_args(&[]).is_err());
    assert!(parse_args(&["--base".into(), "HEAD".into()]).is_err());
    assert!(
        parse_args(&[
            "--base".into(),
            "HEAD".into(),
            "--path".into(),
            "src".into(),
            "--expect".into(),
            "pass.toml".into(),
        ])
        .is_err()
    );
    assert_eq!(
        parse_args(&[
            "--base".into(),
            "HEAD~1".into(),
            "--path".into(),
            "src".into(),
        ])
        .unwrap()
        .unwrap(),
        Args {
            input: Input::Base {
                base: "HEAD~1".to_owned(),
                path: PathBuf::from("src"),
            },
            top: 20,
            output: OutputArgs::default(),
        }
    );
}

#[test]
fn diff_args_parse_json_sections_and_reject_unknown_sections() {
    let parsed = parse_args(&[
        "--base".into(),
        "HEAD~1".into(),
        "--path".into(),
        "src".into(),
        "--json".into(),
        "--section".into(),
        "totals,dependencies".into(),
    ])
    .unwrap()
    .unwrap();

    assert!(parsed.output.json);
    assert!(parsed.output.wants("totals"));
    assert!(parsed.output.wants("dependencies"));
    assert!(!parsed.output.wants("interface"));
    assert!(!parsed.output.named("internal"));
    let internal = parse_args(&[
        "--base".into(),
        "HEAD~1".into(),
        "--path".into(),
        "src".into(),
        "--section".into(),
        "internal".into(),
    ])
    .unwrap()
    .unwrap();
    assert!(internal.output.named("internal"));
    assert!(
        parse_args(&[
            "--base".into(),
            "HEAD~1".into(),
            "--path".into(),
            "src".into(),
            "--section".into(),
            "unknown".into(),
        ])
        .is_err()
    );
}

#[test]
fn assembly_delta_uses_the_per_function_maximum() {
    let base_edges = [
        reference_edge("src/a.rs", "One", Some(10)),
        reference_edge("src/a.rs", "Two", Some(10)),
        reference_edge("src/a.rs", "Three", Some(30)),
        reference_edge("src/a.rs", "Four", Some(30)),
        reference_edge("src/a.rs", "Outside", None),
    ];
    let current_edges = [
        reference_edge("src/a.rs", "One", Some(10)),
        reference_edge("src/a.rs", "Two", Some(10)),
        reference_edge("src/a.rs", "Three", Some(10)),
        reference_edge("src/a.rs", "Four", Some(10)),
        reference_edge("src/a.rs", "Outside", None),
    ];
    let paths = [PathBuf::from("src/a.rs")];
    let base = collect_reference_edges(base_edges.iter(), &paths, &[]);
    let current = collect_reference_edges(current_edges.iter(), &paths, &[]);
    let pair = ("caller".to_owned(), "target".to_owned());

    assert_eq!(base[&pair].assembly(), 2);
    assert_eq!(current[&pair].assembly(), 4);
}

#[test]
fn assembly_folds_one_owner_type_into_one_item_like_the_dossier() {
    let target = Source::new(
        "src/target.rs",
        "pub struct Rec;\nimpl Rec {\n    pub fn new() -> Self { Self }\n    pub fn with(self) -> Self { self }\n}\npub fn open() {}\n",
    );
    let syntax = super::super::syntax::analyze_sources(&[target], &BTreeSet::new());
    let mut edges = [
        reference_edge("src/a.rs", "Rec", Some(10)),
        reference_edge("src/a.rs", "new", Some(10)),
        reference_edge("src/a.rs", "with", Some(10)),
        reference_edge("src/a.rs", "open", Some(10)),
    ];
    for (edge, line) in edges.iter_mut().zip([1, 3, 4, 6]) {
        edge.to_line = line;
    }
    let paths = [PathBuf::from("src/a.rs")];

    let unfolded = collect_reference_edges(edges.iter(), &paths, &[]);
    let folded = collect_reference_edges(edges.iter(), &paths, &syntax.files);
    let pair = ("caller".to_owned(), "target".to_owned());

    assert_eq!(unfolded[&pair].assembly(), 4);
    assert_eq!(folded[&pair].assembly(), 2);
}

#[test]
fn assembly_delta_excludes_aliases_but_keeps_module_level_pairs() {
    let sources = [Source::new(
        "src/target.rs",
        "pub type Alias = ();\npub fn open() {}",
    )];
    let syntax = super::super::syntax::analyze_sources(&sources, &BTreeSet::new());
    let mut edges = vec![reference_edge("src/a.rs", "Alias", Some(10))];
    let paths = [PathBuf::from("src/a.rs")];
    assert!(collect_reference_edges(edges.iter(), &paths, &syntax.files).is_empty());
    edges[0].from_fn = None;
    assert!(collect_reference_edges(edges.iter(), &paths, &syntax.files).is_empty());
    edges.push(reference_edge("src/a.rs", "open", None));
    edges[1].to_line = 2;
    let rows = collect_reference_edges(edges.iter(), &paths, &syntax.files);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.values().next().unwrap().assembly(), 0);
}

#[test]
fn contract_assembly_excludes_type_alias_references() {
    let facts = facts_for_sources(
        vec![
            Source::new("src/caller.rs", "fn run() {}"),
            Source::new("src/target.rs", "pub type Alias = ();"),
        ],
        References {
            edges: vec![reference_edge("src/caller.rs", "Alias", Some(1))],
            ..References::default()
        },
    );
    let expectation = AssemblyExpectation {
        from: "caller".into(),
        to: "target".into(),
        max_items: 0,
    };
    assert_eq!(
        contract_assembly(Path::new("."), &facts, &expectation, false).unwrap(),
        0
    );
}

#[test]
fn moved_interface_rows_are_filtered_and_sorted_by_delta_then_pair() {
    let rows = [
        interface_row("z", "target", 1, 2, false),
        interface_row("b", "target", 5, 2, false),
        interface_row("a", "target", 1, 1, true),
        interface_row("unchanged", "target", 2, 2, false),
    ];

    let moved = moved_interface_rows(&rows);

    assert_eq!(
        moved
            .iter()
            .map(|row| row.from.as_str())
            .collect::<Vec<_>>(),
        ["b", "z", "a"]
    );
}

#[test]
fn interface_line_shift_does_not_move_the_heaviest_function() {
    let paths = [PathBuf::from("src/a.rs")];
    let base_edges = [reference_edge("src/a.rs", "One", Some(10))];
    let current_edges = [reference_edge("src/a.rs", "One", Some(20))];
    let base = collect_reference_edges(base_edges.iter(), &paths, &[]);
    let current = collect_reference_edges(current_edges.iter(), &paths, &[]);

    let rows = interface_rows(&base, &current);

    assert_eq!(rows.len(), 1);
    assert_ne!(rows[0].base_heaviest, rows[0].current_heaviest);
    assert!(!rows[0].moved);
}

#[test]
fn diff_expect_requires_call_site_shrink() {
    let contract = contract(-1);
    let checks = [AssemblyCheck {
        expectation: contract.assembly[0].clone(),
        base: 4,
        current: 4,
    }];
    let rows = expectation_rows(
        &contract,
        -2,
        ExpectationChecks {
            assembly: &checks,
            ..ExpectationChecks::default()
        },
        &[],
        &measured_evidence(),
    );

    assert!(!rows[1].landed);
    assert!(rows[1].detail.contains("4 → 4"));
}

#[test]
fn diff_expect_enforces_negative_sloc_budget() {
    let contract = contract(-3);
    let checks = [AssemblyCheck {
        expectation: contract.assembly[0].clone(),
        base: 4,
        current: 2,
    }];

    let landed = |delta| {
        expectation_rows(
            &contract,
            delta,
            ExpectationChecks {
                assembly: &checks,
                ..ExpectationChecks::default()
            },
            &[],
            &measured_evidence(),
        )[0]
        .landed
    };
    assert!(!landed(-2));
    assert!(landed(-3));
}

#[test]
fn diff_expect_positive_module_ceiling_accepts_falling_esc() {
    let mut contract = contract(2);
    contract.esc.push(EscExpectation {
        path: PathBuf::from("src/message"),
        max: 2,
    });
    let checks = [EscCheck {
        expectation: contract.esc[0].clone(),
        base: 3,
        current: 2,
    }];
    let rows = expectation_rows(
        &contract,
        2,
        ExpectationChecks {
            esc: &checks,
            ..ExpectationChecks::default()
        },
        &[],
        &measured_evidence(),
    );

    assert!(rows.iter().any(|row| row.assertion == "module narrowing"));
    assert!(rows.iter().all(|row| row.landed));
}

#[test]
fn diff_expect_positive_module_ceiling_rejects_no_falling_esc() {
    for max in [None, Some(3), Some(4)] {
        let mut contract = contract(2);
        contract.esc = max
            .map(|max| EscExpectation {
                path: PathBuf::from("src/message"),
                max,
            })
            .into_iter()
            .collect();
        let checks: Vec<_> = contract
            .esc
            .iter()
            .map(|expectation| EscCheck {
                expectation: expectation.clone(),
                base: 3,
                current: 2,
            })
            .collect();
        let rows = expectation_rows(
            &contract,
            -1,
            ExpectationChecks {
                esc: &checks,
                ..ExpectationChecks::default()
            },
            &[],
            &measured_evidence(),
        );
        let row = rows
            .iter()
            .find(|row| row.assertion == "module narrowing")
            .unwrap();

        assert!(!row.landed);
        assert!(
            row.detail
                .contains("a positive ceiling needs an esc max below its base")
        );
        match max {
            Some(max) => assert!(
                row.detail
                    .contains(&format!("`src/message` at {max} over base 3"))
            ),
            None => assert!(row.detail.contains("the contract has no esc rows")),
        }
        assert!(
            rows.iter()
                .filter(|row| row.assertion != "module narrowing")
                .all(|row| row.landed)
        );
    }
}

#[test]
fn diff_expect_positive_seam_ceiling_needs_no_falling_esc() {
    let mut contract = contract(2);
    contract.kind = PassKind::Seam;
    let rows = expectation_rows(
        &contract,
        2,
        ExpectationChecks::default(),
        &[],
        &measured_evidence(),
    );

    assert!(!rows.iter().any(|row| row.assertion == "module narrowing"));
    assert!(rows.iter().all(|row| row.landed));
}

#[test]
fn diff_expect_positive_tooling_ceiling_needs_no_falling_esc() {
    let mut contract = contract(160);
    contract.kind = PassKind::Tooling;
    let rows = expectation_rows(
        &contract,
        160,
        ExpectationChecks::default(),
        &[],
        &measured_evidence(),
    );

    assert!(!rows.iter().any(|row| row.assertion == "module narrowing"));
    assert!(rows.iter().all(|row| row.landed));
}

#[test]
fn diff_expect_rejects_esc_excess() {
    let mut contract = contract(-1);
    contract.esc.push(EscExpectation {
        path: PathBuf::from("src/message"),
        max: 2,
    });
    let checks = [EscCheck {
        expectation: contract.esc[0].clone(),
        base: 1,
        current: 3,
    }];

    let rows = expectation_rows(
        &contract,
        -2,
        ExpectationChecks {
            esc: &checks,
            ..ExpectationChecks::default()
        },
        &[],
        &measured_evidence(),
    );
    let row = rows
        .iter()
        .find(|row| row.assertion == "esc `src/message`")
        .unwrap();

    assert!(!row.landed);
    assert_eq!(row.detail, "base 1 → current 3 → max 2; excess 1");
}

#[test]
fn diff_expect_rejects_still_defined_delete_item() {
    let mut contract = contract(-1);
    contract.delete.push(DeleteExpectation {
        item: "message::OLD".to_owned(),
    });
    let checks = [DeleteCheck {
        expectation: contract.delete[0].clone(),
        current: Some(DefinitionSite {
            path: PathBuf::from("src/message.rs"),
            line: 27,
        }),
    }];

    let rows = expectation_rows(
        &contract,
        -2,
        ExpectationChecks {
            delete: &checks,
            ..ExpectationChecks::default()
        },
        &[],
        &measured_evidence(),
    );
    let row = rows
        .iter()
        .find(|row| row.assertion == "delete `message::OLD`")
        .unwrap();

    assert!(!row.landed);
    assert_eq!(row.detail, "still defined at src/message.rs:27");
}

#[test]
fn diff_expect_rejects_unmoved_rehome_item() {
    let mut contract = contract(-1);
    contract.rehome.push(item_rehome("message::Thing", "store"));
    let checks = [RehomeCheck {
        expectation: contract.rehome[0].clone(),
        item: "message::Thing".to_owned(),
        old: Some(DefinitionSite {
            path: PathBuf::from("src/message.rs"),
            line: 27,
        }),
        destinations: Vec::new(),
    }];

    let rows = expectation_rows(
        &contract,
        -2,
        ExpectationChecks {
            rehome: &checks,
            ..ExpectationChecks::default()
        },
        &[],
        &measured_evidence(),
    );
    let row = rows
        .iter()
        .find(|row| row.assertion == "rehome message::Thing → store")
        .unwrap();

    assert!(!row.landed);
    assert_eq!(row.detail, "still defined at src/message.rs:27");
}

#[test]
fn diff_expect_accepts_moved_rehome_item() {
    let mut contract = contract(-1);
    contract.rehome.push(item_rehome("message::Thing", "store"));
    let checks = [RehomeCheck {
        expectation: contract.rehome[0].clone(),
        item: "message::Thing".to_owned(),
        old: None,
        destinations: vec![DefinitionSite {
            path: PathBuf::from("src/store/model.rs"),
            line: 12,
        }],
    }];

    let rows = expectation_rows(
        &contract,
        -2,
        ExpectationChecks {
            rehome: &checks,
            ..ExpectationChecks::default()
        },
        &[],
        &measured_evidence(),
    );
    let row = rows
        .iter()
        .find(|row| row.assertion == "rehome message::Thing → store")
        .unwrap();

    assert!(row.landed);
    assert_eq!(row.detail, "moved");
}

#[test]
fn diff_expect_lists_every_site_of_a_rehome_defined_twice() {
    let mut contract = contract(-1);
    contract.rehome.push(item_rehome("message::Thing", "store"));
    let checks = [RehomeCheck {
        expectation: contract.rehome[0].clone(),
        item: "message::Thing".to_owned(),
        old: None,
        destinations: vec![
            DefinitionSite {
                path: PathBuf::from("src/store/record.rs"),
                line: 12,
            },
            DefinitionSite {
                path: PathBuf::from("src/store.rs"),
                line: 4,
            },
        ],
    }];

    let rows = expectation_rows(
        &contract,
        -2,
        ExpectationChecks {
            rehome: &checks,
            ..ExpectationChecks::default()
        },
        &[],
        &measured_evidence(),
    );
    let row = rows
        .iter()
        .find(|row| row.assertion == "rehome message::Thing → store")
        .unwrap();

    assert!(!row.landed);
    assert_eq!(
        row.detail,
        "defined 2 times under store: src/store/record.rs:12, src/store.rs:4"
    );
}

#[test]
fn diff_expect_rejects_dependency_excess() {
    let base = two_file_dependency_facts("use crate::agents::Thing;");
    let current = two_file_dependency_facts("use crate::agents::Thing;");
    let expectation = DependencyExpectation {
        from: "store".to_owned(),
        to: "agents".to_owned(),
        max_sites: 0,
    };
    let mut contract = contract(-1);
    contract.dependency.push(expectation.clone());
    let checks = [DependencyCheck {
        base: contract_dependency_sites(&base, &expectation),
        current: contract_dependency_sites(&current, &expectation),
        expectation,
    }];

    let rows = expectation_rows(
        &contract,
        -2,
        ExpectationChecks {
            dependency: &checks,
            ..ExpectationChecks::default()
        },
        &[],
        &measured_evidence(),
    );
    let row = rows
        .iter()
        .find(|row| row.assertion == "dependency store → agents")
        .unwrap();

    assert!(!row.landed);
    assert_eq!(row.detail, "base 1 → current 1 → max 0; excess 1");
}

#[test]
fn diff_expect_accepts_dependency_within_max() {
    let base = two_file_dependency_facts("use crate::agents::Thing;");
    let current = two_file_dependency_facts("");
    let expectation = DependencyExpectation {
        from: "store".to_owned(),
        to: "agents".to_owned(),
        max_sites: 0,
    };
    let mut contract = contract(-1);
    contract.dependency.push(expectation.clone());
    let checks = [DependencyCheck {
        base: contract_dependency_sites(&base, &expectation),
        current: contract_dependency_sites(&current, &expectation),
        expectation,
    }];

    let rows = expectation_rows(
        &contract,
        -2,
        ExpectationChecks {
            dependency: &checks,
            ..ExpectationChecks::default()
        },
        &[],
        &measured_evidence(),
    );
    let row = rows
        .iter()
        .find(|row| row.assertion == "dependency store → agents")
        .unwrap();

    assert!(row.landed);
    assert_eq!(row.detail, "base 1 → current 0 → max 0");
}

#[test]
fn dependency_sites_split_crossing_from_internal_movement() {
    let base = facts_for_sources(
        vec![
            Source::new("src/scope/mod.rs", "pub fn run() {}"),
            Source::new("src/scope/sibling.rs", "pub struct Inside;"),
            Source::new("src/outside.rs", "pub struct Outside;"),
        ],
        References::default(),
    );
    let current = facts_for_sources(
        vec![
            Source::new(
                "src/scope/mod.rs",
                "use crate::outside::Outside;\nuse crate::scope::sibling::Inside;\npub fn run(_: Outside, _: Inside) { crate::scope::helper(); }\nfn helper() {}",
            ),
            Source::new("src/scope/sibling.rs", "pub struct Inside;"),
            Source::new("src/outside.rs", "pub struct Outside;"),
        ],
        References::default(),
    );
    let paths = [PathBuf::from("src/scope")];
    let base_sites = dependencies(&base, &paths, None);
    let current_sites = dependencies(&current, &paths, None);
    let added = difference(&current_sites, &base_sites);
    let counts = dependency_counts(&current_sites);

    assert_eq!(added.len(), 2);
    assert_eq!(added.iter().filter(|site| site.crossing).count(), 1);
    assert_eq!(added.iter().filter(|site| !site.crossing).count(), 1);
    assert_eq!(counts.get("unranked"), Some(&1));
    assert_eq!(counts.get("internal"), Some(&1));
}

#[test]
fn diff_expect_rejects_changes_outside_paths() {
    let changed = BTreeSet::from([
        PathBuf::from("src/store/mod.rs"),
        PathBuf::from("README.md"),
    ]);
    let (_, outside) = split_changed_paths(&changed, &[PathBuf::from("src/store")]);
    let contract = contract(-1);
    let checks = [AssemblyCheck {
        expectation: contract.assembly[0].clone(),
        base: 4,
        current: 2,
    }];
    let rows = expectation_rows(
        &contract,
        -2,
        ExpectationChecks {
            assembly: &checks,
            ..ExpectationChecks::default()
        },
        &outside,
        &measured_evidence(),
    );

    assert_eq!(outside, [PathBuf::from("README.md")]);
    assert!(
        !rows
            .iter()
            .find(|row| row.assertion == "changed paths")
            .unwrap()
            .landed
    );
}

#[test]
fn contract_assembly_treats_a_base_only_missing_endpoint_as_zero() {
    let root = tempfile::tempdir().unwrap();
    let sources = vec![Source::new("src/caller.rs", "fn call() {}")];
    let syntax = super::super::syntax::analyze_sources(&sources, &BTreeSet::new());
    let facts = Facts {
        root: root.path().to_path_buf(),
        scope: PathBuf::from("."),
        revision: None,
        mod_index: super::super::syntax::ModIndex::new(&syntax.files),
        known_modules: syntax
            .files
            .iter()
            .map(|file| file.module_path.clone())
            .collect(),
        defined_names: super::super::facts::defined_names(&syntax),
        unique_fields: super::super::facts::unique_fields(&syntax),
        defining_modules: super::super::facts::defining_modules(&syntax),
        binaries: super::super::modules::BinaryTargets::new(&syntax.files),
        syntax,
        sources,
        crate_names: BTreeSet::new(),
        sizes: BTreeMap::new(),
        history: None,
        metrics: None,
        references: Some(References::default()),
    };
    let expectation = AssemblyExpectation {
        from: "caller".to_owned(),
        to: "newmod".to_owned(),
        max_items: 1,
    };

    assert_eq!(
        contract_assembly(root.path(), &facts, &expectation, true).unwrap(),
        0
    );
    assert!(
        contract_assembly(root.path(), &facts, &expectation, false)
            .unwrap_err()
            .to_string()
            .contains("atlas diff contract assembly.to")
    );
    let mut no_refs = facts;
    no_refs.references = None;
    let present = AssemblyExpectation {
        from: "caller".to_owned(),
        to: "caller".to_owned(),
        max_items: 1,
    };
    assert!(
        contract_assembly(root.path(), &no_refs, &present, false)
            .unwrap_err()
            .to_string()
            .contains("requires SCIP references")
    );
}

#[test]
fn declaration_only_mod_never_becomes_newly_unresolved() {
    let mut base = facts_for_source("pub mod child;", References::default());
    let key = {
        let file = &base.syntax.files[0];
        let item = file
            .pub_items
            .iter()
            .find(|item| item.kind == "mod")
            .unwrap();
        ItemKey::new(file, item)
    };
    base.references
        .as_mut()
        .unwrap()
        .items
        .insert(key, ItemRefs::default());
    let current = facts_for_source("pub mod child;", References::default());
    let paths = [PathBuf::from("src/lib.rs")];

    assert!(
        boundary_surfaces(&current, &paths)[0]
            .items
            .iter()
            .any(|item| item.id.kind == "mod")
    );
    assert!(
        evidence(&base, &current, &paths)
            .newly_unresolved
            .as_deref()
            .is_some_and(<[_]>::is_empty)
    );
}

#[test]
fn diff_reports_boundary_esc_not_leaf_sums() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("src/domain")).unwrap();
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"atlas-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(root.path().join("src/lib.rs"), "pub mod domain;\n").unwrap();
    fs::write(root.path().join("src/domain/mod.rs"), "mod detail;\n").unwrap();
    fs::write(
        root.path().join("src/domain/detail.rs"),
        "pub fn helper() {}\n",
    )
    .unwrap();
    let facts = Facts::load(root.path(), Path::new(".")).unwrap();

    let boundary = boundary_surfaces(&facts, &[PathBuf::from("src/domain")]);
    let leaf = escaping_items_for_boundary(
        &[facts
            .syntax
            .files
            .iter()
            .find(|file| file.path == Path::new("src/domain/detail.rs"))
            .unwrap()],
        "domain::detail",
        &facts.mod_index,
    );

    assert!(boundary[0].items.is_empty());
    assert_eq!(leaf.len(), 1);
}

#[test]
fn changed_paths_are_grouped_and_bounded_for_markdown() {
    let paths = vec![
        PathBuf::from("README.md"),
        PathBuf::from("docs/guide/start.md"),
        PathBuf::from("crates/rimz/src/message/deliver.rs"),
        PathBuf::from("xtask/src/atlas/diff.rs"),
    ];
    let mut output = String::new();

    write_changed_paths(&mut output, "outside", &paths, 3);

    assert!(output.contains("| outside | `(root)` | `README.md` |"));
    assert!(output.contains("| outside | `docs/` | `docs/guide/start.md` |"));
    assert!(output.contains("| outside | `message` | `crates/rimz/src/message/deliver.rs` |"));
    assert!(!output.contains("xtask/src/atlas/diff.rs"));
    assert!(output.contains("_1 more omitted._"));
}

fn contract(max_production_sloc_delta: i64) -> PassContract {
    PassContract {
        version: 1,
        base: "HEAD".to_owned(),
        kind: super::super::contract::PassKind::Module,
        paths: vec![PathBuf::from("src")],
        max_production_sloc_delta,
        assembly: vec![AssemblyExpectation {
            from: "caller".to_owned(),
            to: "target".to_owned(),
            max_items: 3,
        }],
        esc: Vec::new(),
        delete: Vec::new(),
        rehome: Vec::new(),
        dependency: Vec::new(),
        cx: Vec::new(),
    }
}

#[test]
fn cx_rows_round_caps_and_report_absence_and_missing_metrics() {
    for (base, current, max, landed, detail) in [
        (
            Ok(Some(8.0)),
            Ok(Some(5.04)),
            5.0,
            true,
            "base 8.0 → current 5.0 → max 5.0",
        ),
        (Ok(Some(8.0)), Ok(Some(5.16)), 5.04, false, "; excess 0.2"),
        (Ok(None), Ok(Some(5.0)), 5.0, true, "base absent"),
        (Ok(Some(8.0)), Ok(None), 0.0, true, "current absent"),
        (Ok(Some(8.0)), Err("no metric"), 5.0, false, "no metric"),
        (Err("no metric"), Ok(Some(5.0)), 5.0, false, "no metric"),
    ] {
        let checks = [CxCheck {
            expectation: CxExpectation {
                item: Some("cli::run".into()),
                path: None,
                max,
            },
            base,
            current,
        }];
        let rows = expectation_rows(
            &contract(0),
            0,
            ExpectationChecks {
                cx: &checks,
                ..Default::default()
            },
            &[],
            &measured_evidence(),
        );
        let row = rows
            .iter()
            .find(|row| row.assertion == "cx cli::run")
            .expect("cx row emitted");
        assert_eq!(row.landed, landed);
        assert!(row.detail.contains(detail), "{}", row.detail);
    }
}

#[test]
fn cx_rounding_matches_survey_display() {
    for value in [1.25, 1.15, 1.05, 5.04, 5.16] {
        assert_eq!(
            rounded_cx(value),
            format!("{value:.1}").parse::<f64>().unwrap()
        );
    }
}

#[test]
fn cx_pairs_by_name_and_span_and_sums_directory_with_sibling() {
    use super::super::metrics::{FunctionMetric, MetricsReport};
    let mut facts = facts_for_sources(
        vec![
            Source::new("src/cli.rs", "#[inline]\nfn run() { fn nested() {} }"),
            Source::new("src/cli/child.rs", "fn run() {}"),
            Source::new("src/client.rs", "fn run() {}"),
        ],
        References::default(),
    );
    facts.metrics = Some(MetricsReport {
        module_scores: BTreeMap::new(),
        functions: [
            ("src/cli.rs", "run", 2, 3.0),
            ("src/cli.rs", "wrong", 1, 20.0),
            ("src/cli.rs", "run", 99, 30.0),
            ("src/cli/child.rs", "run", 1, 4.0),
            ("src/client.rs", "run", 1, 50.0),
        ]
        .into_iter()
        .map(|(path, name, line, score)| FunctionMetric {
            path: path.into(),
            name: name.into(),
            line,
            score,
            module: String::new(),
            cyclomatic: 0.0,
            cognitive: 0.0,
            sloc: 0.0,
        })
        .collect(),
    });
    let mut row = CxExpectation {
        item: Some("cli::run".into()),
        path: None,
        max: 0.0,
    };
    assert_eq!(cx_value(&facts, &row), Ok(Some(3.0)));
    row.item = Some("cli::nested".into());
    assert_eq!(cx_value(&facts, &row), Err("no metric"));
    row.item = Some("cli::absent".into());
    assert_eq!(cx_value(&facts, &row), Ok(None));
    row.item = None;
    row.path = Some("src/cli".into());
    assert_eq!(cx_value(&facts, &row), Ok(Some(57.0)));
    row.path = Some("src/cli/child.rs".into());
    assert_eq!(cx_value(&facts, &row), Ok(Some(4.0)));
}

#[test]
fn bin_to_lib_rehome_lands() {
    let base = facts_for_sources(
        vec![
            Source::new("src/main.rs", "mod cli; fn main() {}"),
            Source::new("src/cli.rs", "mod loop_cmd;"),
            Source::new("src/cli/loop_cmd.rs", "pub(super) fn run_one() {}"),
            Source::new("src/lib.rs", "pub mod harness;"),
            Source::new("src/harness.rs", "pub mod schedule;"),
            Source::new("src/harness/schedule.rs", ""),
        ],
        References::default(),
    );
    let current = facts_for_sources(
        base.sources
            .iter()
            .map(|source| {
                Source::new(
                    source.path.clone(),
                    match source.path.to_str().unwrap() {
                        "src/cli/loop_cmd.rs" => "",
                        "src/harness/schedule.rs" => "pub fn run_one() {}",
                        _ => &source.text,
                    },
                )
            })
            .collect(),
        References::default(),
    );
    let item = "cli::loop_cmd::run_one";
    assert!(definition_site(&base.syntax.files, item).is_some());
    let checks = [RehomeCheck {
        expectation: item_rehome(item, "harness::schedule"),
        item: item.into(),
        old: definition_site(&current.syntax.files, item),
        destinations: definition_sites(&current.syntax.files, "harness::schedule", item, None),
    }];
    let rows = expectation_rows(
        &contract(0),
        0,
        ExpectationChecks {
            rehome: &checks,
            ..Default::default()
        },
        &[],
        &measured_evidence(),
    );
    assert!(
        rows.iter()
            .find(|row| row.assertion.starts_with("rehome "))
            .unwrap()
            .landed
    );
}

fn item_rehome(item: &str, to: &str) -> RehomeExpectation {
    RehomeExpectation {
        item: Some(item.to_owned()),
        from: None,
        to: to.to_owned(),
        min_decisions: None,
    }
}

fn facts_for_source(source: &str, references: References) -> Facts {
    facts_for_sources(vec![Source::new("src/lib.rs", source)], references)
}

fn facts_for_sources(sources: Vec<Source>, references: References) -> Facts {
    let syntax = super::super::syntax::analyze_sources(&sources, &BTreeSet::new());
    Facts {
        root: PathBuf::from("."),
        scope: PathBuf::from("."),
        revision: None,
        mod_index: super::super::syntax::ModIndex::new(&syntax.files),
        known_modules: syntax
            .files
            .iter()
            .map(|file| file.module_path.clone())
            .collect(),
        defined_names: super::super::facts::defined_names(&syntax),
        unique_fields: super::super::facts::unique_fields(&syntax),
        defining_modules: super::super::facts::defining_modules(&syntax),
        binaries: super::super::modules::BinaryTargets::new(&syntax.files),
        syntax,
        sources,
        crate_names: BTreeSet::new(),
        sizes: BTreeMap::new(),
        history: None,
        metrics: None,
        references: Some(references),
    }
}

fn two_file_dependency_facts(store: &str) -> Facts {
    facts_for_sources(
        vec![
            Source::new("src/store.rs", store),
            Source::new("src/agents.rs", "pub struct Thing;"),
        ],
        References::default(),
    )
}

fn reference_edge(path: &str, item: &str, function_line: Option<usize>) -> Edge {
    Edge {
        from_path: PathBuf::from(path),
        to_path: PathBuf::from("src/target.rs"),
        from: "caller".to_owned(),
        to: "target".to_owned(),
        to_line: 1,
        item: item.to_owned(),
        site_kind: SourceKind::Production,
        cross_target: false,
        from_line: function_line.unwrap_or(1),
        from_fn: function_line.map(|line| FnRef {
            label: "run".to_owned(),
            line,
        }),
    }
}

fn interface_row(
    from: &str,
    to: &str,
    base: usize,
    current: usize,
    heaviest_moved: bool,
) -> InterfaceRow {
    InterfaceRow {
        from: from.to_owned(),
        to: to.to_owned(),
        base,
        current,
        base_heaviest: Some("base".to_owned()),
        current_heaviest: Some(if heaviest_moved { "current" } else { "base" }.to_owned()),
        moved: base != current || heaviest_moved,
    }
}

#[test]
fn contract_assembly_from_an_ancestor_skips_the_targets_own_functions() {
    let root = tempfile::tempdir().unwrap();
    let sources = vec![
        Source::new("src/cli.rs", "fn dispatch() {}"),
        Source::new(
            "src/cli/exec.rs",
            "pub fn run_exec() {}\npub fn settle() {}\npub fn spawn() {}",
        ),
    ];
    let syntax = super::super::syntax::analyze_sources(&sources, &BTreeSet::new());
    let edge = |from: &str, path: &str, function: &str, item: &str| Edge {
        from_path: PathBuf::from(path),
        to_path: PathBuf::from("src/cli/exec.rs"),
        from: from.to_owned(),
        from_line: 1,
        from_fn: Some(FnRef {
            label: function.to_owned(),
            line: 1,
        }),
        to: "cli::exec".to_owned(),
        to_line: 1,
        item: item.to_owned(),
        site_kind: SourceKind::Production,
        cross_target: false,
    };
    let references = References {
        edges: vec![
            edge("cli", "src/cli.rs", "dispatch", "run_exec"),
            edge("cli::exec", "src/cli/exec.rs", "run_exec", "settle"),
            edge("cli::exec", "src/cli/exec.rs", "run_exec", "spawn"),
        ],
        ..References::default()
    };
    let facts = Facts {
        root: root.path().to_path_buf(),
        scope: PathBuf::from("."),
        revision: None,
        mod_index: super::super::syntax::ModIndex::new(&syntax.files),
        known_modules: syntax
            .files
            .iter()
            .map(|file| file.module_path.clone())
            .collect(),
        defined_names: super::super::facts::defined_names(&syntax),
        unique_fields: super::super::facts::unique_fields(&syntax),
        defining_modules: super::super::facts::defining_modules(&syntax),
        binaries: super::super::modules::BinaryTargets::new(&syntax.files),
        syntax,
        sources,
        crate_names: BTreeSet::new(),
        sizes: BTreeMap::new(),
        history: None,
        metrics: None,
        references: Some(references),
    };
    let expectation = AssemblyExpectation {
        from: "cli".to_owned(),
        to: "cli::exec".to_owned(),
        max_items: 1,
    };

    assert_eq!(
        contract_assembly(root.path(), &facts, &expectation, false).unwrap(),
        1,
        "`run_exec` inside the target assembles nothing for `cli`"
    );
}

fn measured_evidence() -> Evidence {
    Evidence {
        base_parse_failures: Vec::new(),
        current_parse_failures: Vec::new(),
        newly_unresolved: Some(Vec::new()),
    }
}

fn rows_for(checks: ExpectationChecks<'_>) -> Vec<ExpectationRow> {
    expectation_rows(&contract(0), 0, checks, &[], &measured_evidence())
}

fn row<'a>(rows: &'a [ExpectationRow], assertion: &str) -> &'a ExpectationRow {
    rows.iter()
        .find(|row| row.assertion == assertion)
        .unwrap_or_else(|| panic!("no `{assertion}` row in {rows:?}"))
}

#[test]
fn delete_of_a_private_function_lands_only_once_it_is_gone() {
    let key = "cli::exec::settle";
    for (source, landed, detail) in [
        (
            "/// Settles.\nfn settle() {}\nfn run() {}",
            false,
            "still defined at src/cli/exec.rs:1",
        ),
        ("fn run() {}", true, "deleted"),
    ] {
        let current = facts_for_sources(
            vec![Source::new("src/cli/exec.rs", source)],
            References::default(),
        );
        let checks = [DeleteCheck {
            expectation: DeleteExpectation { item: key.into() },
            current: definition_site(&current.syntax.files, key),
        }];
        let rows = rows_for(ExpectationChecks {
            delete: &checks,
            ..Default::default()
        });
        let row = row(&rows, "delete `cli::exec::settle`");
        assert_eq!((row.landed, row.detail.as_str()), (landed, detail));
    }
}

#[test]
fn private_function_and_method_rehome_land_when_defined_once_under_to() {
    let base = facts_for_sources(
        vec![Source::new(
            "src/cli/exec.rs",
            "fn settle() {}\nstruct Run;\nimpl Run { fn step(&self) {} }",
        )],
        References::default(),
    );
    for (key, destination, landed) in [
        // A documented `pub fn` is one item and one function: one site.
        (
            "cli::exec::settle",
            "/// Settles.\n#[inline]\npub fn settle() {}",
            true,
        ),
        ("cli::exec::settle", "fn settle() {}", true),
        (
            "cli::exec::settle",
            "fn settle() {}\nstruct Run;\nimpl Run { pub fn settle(&self) {} }",
            true,
        ),
        // The method keeps its owner; a free `step` beside it is no match.
        (
            "cli::exec::Run::step",
            "pub struct Run;\nimpl Run { pub fn step(&self) {} }\nfn step() {}",
            true,
        ),
        // A function and a `pub use` of it are two sites.
        (
            "cli::exec::settle",
            "fn settle() {}\npub use self::settle;",
            false,
        ),
        (
            "cli::exec::settle",
            "mod a { pub fn settle() {} }\nfn settle() {}",
            false,
        ),
        ("cli::exec::settle", "fn other() {}", false),
    ] {
        let current = facts_for_sources(
            vec![
                Source::new("src/cli/exec.rs", "fn run() {}"),
                Source::new("src/harness/run.rs", destination),
            ],
            References::default(),
        );
        let checks = [RehomeCheck {
            expectation: item_rehome(key, "harness"),
            item: key.into(),
            old: definition_site(&current.syntax.files, key),
            destinations: definition_sites(
                &current.syntax.files,
                "harness",
                key,
                rehome_owner(&base.syntax.files, key),
            ),
        }];
        let rows = rows_for(ExpectationChecks {
            rehome: &checks,
            ..Default::default()
        });
        let row = row(&rows, &format!("rehome {key} → harness"));
        assert_eq!(row.landed, landed, "{destination}: {}", row.detail);
    }
}

#[test]
fn trait_method_rehome_counts_required_and_provided_declarations_once() {
    let facts = facts_for_sources(
        vec![Source::new(
            "src/harness.rs",
            "pub trait Trait {\n    fn required(&self);\n    fn provided(&self) {}\n}\n",
        )],
        References::default(),
    );
    for (name, line) in [("required", 2), ("provided", 3)] {
        let key = format!("cli::Trait::{name}");
        let sites = definition_sites(&facts.syntax.files, "harness", &key, Some("Trait"));
        assert_eq!(sites.len(), 1, "{key}: {sites:?}");
        assert_eq!(sites[0].line, line);
    }
}

#[test]
fn assembly_folds_required_and_provided_trait_methods_under_the_trait() {
    let syntax = super::super::syntax::analyze_sources(
        &[Source::new(
            "src/target.rs",
            "pub trait Trait {\n    fn required(&self);\n    fn provided(&self) {}\n}\n",
        )],
        &BTreeSet::new(),
    );
    let mut edges = [
        reference_edge("src/a.rs", "required", Some(10)),
        reference_edge("src/a.rs", "provided", Some(10)),
    ];
    for (edge, line) in edges.iter_mut().zip([2, 3]) {
        edge.to_line = line;
    }
    let folded = collect_reference_edges(edges.iter(), &[PathBuf::from("src/a.rs")], &syntax.files);
    assert_eq!(folded[&("caller".into(), "target".into())].assembly(), 1);
}

#[test]
fn item_rehome_of_a_private_function_drifts_while_the_old_site_stands() {
    let key = "cli::exec::settle";
    let current = facts_for_sources(
        vec![
            Source::new("src/cli/exec.rs", "fn settle() {}"),
            Source::new("src/harness.rs", "pub fn settle() {}"),
        ],
        References::default(),
    );
    let checks = [RehomeCheck {
        expectation: item_rehome(key, "harness"),
        item: key.into(),
        old: definition_site(&current.syntax.files, key),
        destinations: definition_sites(&current.syntax.files, "harness", key, None),
    }];
    let rows = rows_for(ExpectationChecks {
        rehome: &checks,
        ..Default::default()
    });
    let row = row(&rows, "rehome cli::exec::settle → harness");
    assert!(!row.landed);
    assert_eq!(row.detail, "still defined at src/cli/exec.rs:1");
}

fn metric(path: &str, cyclomatic: f64) -> FunctionMetric {
    FunctionMetric {
        // The scope-relative directory, as `metrics::analyze` spells it.
        module: "crates".into(),
        path: path.into(),
        name: "f".into(),
        line: 1,
        cyclomatic,
        cognitive: 0.0,
        sloc: 0.0,
        score: 0.0,
    }
}

fn decision_row_for(base: &[FunctionMetric], current: &[FunctionMetric]) -> ExpectationRow {
    let checks = [DecisionCheck::measure(
        "cli::agents_cmd::exec",
        "harness",
        40,
        base,
        current,
    )];
    let rows = rows_for(ExpectationChecks {
        rehome_logic: &checks,
        ..Default::default()
    });
    row(&rows, "rehome cli::agents_cmd::exec → harness").clone()
}

const EXEC: &str = "crates/rimz/src/cli/agents_cmd/exec.rs";
const EXEC_CHILD: &str = "crates/rimz/src/cli/agents_cmd/exec/settle.rs";
const SIBLING: &str = "crates/rimz/src/cli/agents_cmd/exec_other.rs";
const HARNESS: &str = "crates/rimz/src/harness/run.rs";

#[test]
fn decisions_sum_branch_points_under_the_module_path() {
    let metrics = [
        metric(EXEC, 11.0),
        metric(EXEC_CHILD, 3.0),
        metric(EXEC, 1.0),
        metric(SIBLING, 50.0),
    ];
    assert_eq!(decisions(&metrics, "cli::agents_cmd::exec"), 12);
    assert_eq!(decisions(&metrics, "harness"), 0);
    // Extracting a branchless helper leaves the count where it was.
    assert_eq!(
        decisions(
            &[metric(EXEC, 11.0), metric(EXEC, 1.0)],
            "cli::agents_cmd::exec"
        ),
        decisions(&[metric(EXEC, 11.0)], "cli::agents_cmd::exec"),
    );
}

#[test]
fn logic_rehome_lands_when_from_falls_by_min_and_to_rises_no_more() {
    let row = decision_row_for(
        &[metric(EXEC, 213.0), metric(HARNESS, 81.0)],
        &[metric(EXEC, 161.0), metric(HARNESS, 119.0)],
    );
    assert!(row.landed, "{}", row.detail);
    assert_eq!(
        row.detail,
        "decisions cli::agents_cmd::exec 212 → 160 (-52, min 40); harness 80 → 118 (+38)"
    );
}

#[test]
fn logic_rehome_drifts_when_from_falls_below_min() {
    let row = decision_row_for(
        &[metric(EXEC, 213.0), metric(HARNESS, 81.0)],
        &[metric(EXEC, 201.0), metric(HARNESS, 81.0)],
    );
    assert!(!row.landed);
    assert!(row.detail.ends_with("; fell 12 < min 40"), "{}", row.detail);
}

#[test]
fn logic_rehome_drifts_when_to_rises_more_than_from_fell() {
    let row = decision_row_for(
        &[metric(EXEC, 213.0), metric(HARNESS, 81.0)],
        &[metric(EXEC, 161.0), metric(HARNESS, 141.0)],
    );
    assert!(!row.landed);
    assert!(
        row.detail.ends_with("; harness rose 60 > 52 moved"),
        "{}",
        row.detail
    );
}

#[test]
fn logic_rehome_to_a_new_owner_measures_zero_at_base() {
    let row = decision_row_for(
        &[metric(EXEC, 101.0)],
        &[metric(EXEC, 51.0), metric(HARNESS, 51.0)],
    );
    assert!(row.landed, "{}", row.detail);
    assert!(
        row.detail.ends_with("harness 0 → 50 (+50)"),
        "{}",
        row.detail
    );
}

fn git_in(root: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn git_commit_in(root: &Path, message: &str) -> String {
    git_in(root, &["add", "-A"]);
    git_in(
        root,
        &[
            "-c",
            "user.name=Atlas Test",
            "-c",
            "user.email=atlas@example.invalid",
            "commit",
            "--quiet",
            "-m",
            message,
        ],
    );
    git_in(root, &["rev-parse", "HEAD"])
}

fn git_diff_fixture() -> (tempfile::TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    git_in(root.path(), &["init", "--quiet"]);
    fs::create_dir(root.path().join("src")).unwrap();
    fs::write(
        root.path().join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(root.path().join("src/lib.rs"), "mod caller;\nmod store;\n").unwrap();
    fs::write(root.path().join("src/caller.rs"), "fn call() {}\n").unwrap();
    fs::write(root.path().join("src/store.rs"), "pub fn open() {}\n").unwrap();
    let base = git_commit_in(root.path(), "base");
    (root, base)
}

#[test]
fn diff_run_validates_before_scip_orders_base_first_and_skips_scip_without_assembly() {
    let (root, base) = git_diff_fixture();
    let contracts = tempfile::tempdir().unwrap();

    // Unresolvable base fails before SCIP touches Cargo.lock.
    let bad_base = run(
        root.path(),
        &["--base", "no-such-ref", "--path", "src"].map(String::from),
    )
    .unwrap_err();
    let bad_base_text = format!("{bad_base:#}");
    assert!(
        !bad_base_text.contains("Cargo.lock"),
        "expected base-resolution failure before SCIP, got: {bad_base_text}"
    );

    // Invalid contract fails validation before SCIP touches Cargo.lock.
    let invalid_contract = contracts.path().join("invalid.toml");
    fs::write(
        &invalid_contract,
        format!(
            "version = 2\nbase = \"{base}\"\npaths = [\"src\"]\nmax-production-sloc-delta = 0\n\n[[delete]]\nitem = \"store::missing\"\n"
        ),
    )
    .unwrap();
    let invalid_error = run(
        root.path(),
        &["--expect", invalid_contract.to_str().unwrap()].map(String::from),
    )
    .unwrap_err();
    let invalid_text = format!("{invalid_error:#}");
    assert!(
        invalid_text.contains("store::missing") && !invalid_text.contains("Cargo.lock"),
        "expected contract validation failure before SCIP, got: {invalid_text}"
    );

    // Contract without [[assembly]] succeeds without SCIP and marks SCIP sections not measured.
    let no_assembly = contracts.path().join("no-assembly.toml");
    fs::write(
        &no_assembly,
        format!(
            "version = 2\nbase = \"{base}\"\npaths = [\"src\"]\nmax-production-sloc-delta = 0\n\n[[esc]]\npath = \"src/store.rs\"\nmax = 1\n"
        ),
    )
    .unwrap();
    let json_out = contracts.path().join("report.json");
    let md_out = contracts.path().join("report.md");
    run(
        root.path(),
        &[
            "--expect",
            no_assembly.to_str().unwrap(),
            "--json",
            "--out",
            json_out.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .unwrap();
    run(
        root.path(),
        &[
            "--expect",
            no_assembly.to_str().unwrap(),
            "--out",
            md_out.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .unwrap();

    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_out).unwrap()).unwrap();
    assert!(
        json.get("interface")
            .is_some_and(serde_json::Value::is_null)
    );
    assert!(
        json["evidence"]
            .get("newly_unresolved")
            .is_some_and(serde_json::Value::is_null)
    );
    let evidence_row = json["expectations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["assertion"] == "evidence complete")
        .unwrap();
    assert_eq!(evidence_row["landed"], true);
    let detail = evidence_row["detail"].as_str().unwrap();
    assert!(detail.contains("not measured"), "{detail}");
    assert!(
        !detail.contains("no parse failures or newly unresolved"),
        "{detail}"
    );

    let markdown = fs::read_to_string(&md_out).unwrap();
    assert!(
        markdown.contains("## Call-site interface\n\nNot measured"),
        "{markdown}"
    );
    assert!(markdown.contains("`[[assembly]]`"), "{markdown}");
    assert!(
        markdown.contains("## Incomplete evidence\n\nNo parse failures.")
            && markdown.contains("not measured"),
        "{markdown}"
    );
    assert!(
        !markdown.contains("## Incomplete evidence\n\nNone."),
        "{markdown}"
    );

    // Contract with [[assembly]] indexes base before working tree (hits `<base>:Cargo.lock`
    // rather than working tree's `Cargo.lock for atlas index key`).
    let with_assembly = contracts.path().join("with-assembly.toml");
    fs::write(
        &with_assembly,
        format!(
            "version = 2\nbase = \"{base}\"\npaths = [\"src\"]\nmax-production-sloc-delta = 0\n\n[[assembly]]\nfrom = \"caller\"\nto = \"store\"\nmax-items = 1\n"
        ),
    )
    .unwrap();
    let scip_order_error = run(
        root.path(),
        &["--expect", with_assembly.to_str().unwrap()].map(String::from),
    )
    .unwrap_err();
    let scip_order_text = format!("{scip_order_error:#}");
    assert!(
        scip_order_text.contains(&format!("{base}:Cargo.lock")),
        "expected base index ensured before current, got: {scip_order_text}"
    );
}

#[test]
fn diff_unmeasured_evidence_still_drifts_and_renders_parse_failures() {
    let (root, base) = git_diff_fixture();
    fs::write(root.path().join("src/store.rs"), "pub fn broken(").unwrap();
    let contracts = tempfile::tempdir().unwrap();
    let contract_path = contracts.path().join("pass.toml");
    fs::write(
        &contract_path,
        format!(
            "version = 2\nbase = \"{base}\"\npaths = [\"src\"]\nmax-production-sloc-delta = 0\n"
        ),
    )
    .unwrap();
    let md_out = contracts.path().join("report.md");
    let json_out = contracts.path().join("report.json");

    let md_err = run(
        root.path(),
        &[
            "--expect",
            contract_path.to_str().unwrap(),
            "--out",
            md_out.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .unwrap_err();
    let md_err_text = format!("{md_err:#}");
    assert!(
        md_err_text.contains("evidence complete: parse failures remain")
            && md_err_text.contains("not measured"),
        "{md_err_text}"
    );
    let markdown = fs::read_to_string(&md_out).unwrap();
    assert!(
        markdown.contains("- current parse failure: `src/store.rs`"),
        "{markdown}"
    );
    assert!(
        markdown.contains("- newly unresolved definitions: not measured"),
        "{markdown}"
    );

    let _ = run(
        root.path(),
        &[
            "--expect",
            contract_path.to_str().unwrap(),
            "--json",
            "--out",
            json_out.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .unwrap_err();
    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_out).unwrap()).unwrap();
    assert_eq!(
        json["evidence"]["current_parse_failures"],
        serde_json::json!(["src/store.rs"])
    );
    assert!(
        json["evidence"]
            .get("newly_unresolved")
            .is_some_and(serde_json::Value::is_null)
    );
    assert!(
        json.get("interface")
            .is_some_and(serde_json::Value::is_null)
    );
}

#[test]
fn diff_run_changed_paths_uses_resolved_merge_base_while_keeping_base_name() {
    let (root, _base) = git_diff_fixture();
    git_in(root.path(), &["branch", "-M", "main"]);
    git_in(root.path(), &["checkout", "-q", "-b", "feature"]);
    git_in(root.path(), &["checkout", "-q", "main"]);
    fs::write(root.path().join("README.md"), "trunk advanced\n").unwrap();
    git_commit_in(root.path(), "advance main");
    git_in(root.path(), &["checkout", "-q", "feature"]);
    fs::write(
        root.path().join("src/store.rs"),
        "pub fn open() {}\n// branch change\n",
    )
    .unwrap();

    let contracts = tempfile::tempdir().unwrap();
    let contract_path = contracts.path().join("pass.toml");
    fs::write(
        &contract_path,
        "version = 2\nbase = \"main\"\npaths = [\"src/store.rs\"]\nmax-production-sloc-delta = 0\n",
    )
    .unwrap();
    let json_out = contracts.path().join("report.json");
    let md_out = contracts.path().join("report.md");

    run(
        root.path(),
        &[
            "--expect",
            contract_path.to_str().unwrap(),
            "--json",
            "--out",
            json_out.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .unwrap();
    run(
        root.path(),
        &[
            "--expect",
            contract_path.to_str().unwrap(),
            "--out",
            md_out.to_str().unwrap(),
        ]
        .map(String::from),
    )
    .unwrap();

    let json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&json_out).unwrap()).unwrap();
    assert_eq!(json["files"]["inside"], serde_json::json!(["src/store.rs"]));
    assert_eq!(json["files"]["outside"], serde_json::json!([]));

    let markdown = fs::read_to_string(&md_out).unwrap();
    assert!(
        markdown.starts_with("# Atlas diff — main → working tree\n"),
        "{markdown}"
    );
    assert!(
        markdown.contains("| changed paths | landed | all changes are inside contract paths |"),
        "{markdown}"
    );
    assert!(!markdown.contains("README.md"), "{markdown}");
}
