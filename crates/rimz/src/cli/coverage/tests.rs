use super::*;

fn strip(render_one: impl FnOnce(&mut anstream::StripStream<Vec<u8>>) -> io::Result<()>) -> String {
    let mut stream = anstream::StripStream::new(Vec::new());
    render_one(&mut stream).expect("render to in-memory buffer");
    String::from_utf8(stream.into_inner()).expect("utf-8")
}

fn cell_of(state: GridCellState, detail: &str) -> GridCell {
    GridCell {
        state,
        detail: detail.to_owned(),
    }
}

#[test]
fn human_report_renders_grouped_grids_published_glyphs_and_filtered_detail() {
    let report = CoverageReport {
        adapters: &[],
        features: CoverageMatrix {
            agents: vec![
                "claude".to_owned(),
                "deepseek".to_owned(),
                "amp".to_owned(),
                "testbot".to_owned(),
            ],
            rows: vec![
                GridRow {
                    label: "Live status".to_owned(),
                    group: Some("Observability".to_owned()),
                    cells: vec![
                        cell_of(
                            GridCellState::Ok,
                            "proven: state.turn_starts, state.turn_ends",
                        ),
                        cell_of(
                            GridCellState::Ok,
                            "proven: state.turn_starts, state.turn_ends",
                        ),
                        cell_of(
                            GridCellState::Untested,
                            "untested: state.turn_starts, state.turn_ends",
                        ),
                        cell_of(GridCellState::Untested, "untested: plugin adapter"),
                    ],
                },
                GridRow {
                    label: "Subagents".to_owned(),
                    group: Some("Observability".to_owned()),
                    cells: vec![
                        cell_of(
                            GridCellState::Ok,
                            "proven: subagents.child_appears_at_start",
                        ),
                        cell_of(
                            GridCellState::Partial,
                            "proven: subagents.child_appears_at_start; untested: subagents.child_name_or_type",
                        ),
                        cell_of(
                            GridCellState::Absent,
                            "unsupported: subagents.child_appears_at_start",
                        ),
                        cell_of(GridCellState::Untested, "untested: plugin adapter"),
                    ],
                },
                GridRow {
                    label: "Plan and quota".to_owned(),
                    group: Some("Sessions and usage".to_owned()),
                    cells: vec![
                        cell_of(GridCellState::Ok, "proven: account.subscription_plan"),
                        cell_of(
                            GridCellState::NotApplicable,
                            "no surface: account.subscription_plan",
                        ),
                        cell_of(
                            GridCellState::Untested,
                            "untested: account.subscription_plan",
                        ),
                        cell_of(GridCellState::Untested, "untested: plugin adapter"),
                    ],
                },
            ],
        },
        capabilities: CoverageMatrix {
            agents: Vec::new(),
            rows: Vec::new(),
        },
        coverage: None,
        hooks_matrix: None,
    };

    let out = strip(|w| render_human(&report, w));
    assert!(out.contains("RimZ coverage"), "{out}");
    assert!(out.contains("Observability"), "{out}");
    assert!(out.contains("Sessions and usage"), "{out}");
    assert!(
        out.contains("legend ● proven   ◐ partial   ✗ unsupported   ? untested   – n/a"),
        "published legend missing:\n{out}"
    );
    assert!(out.contains(FEATURES_ACTION_NOTE), "{out}");

    let detail = out.split_once("DETAIL").expect("DETAIL block").1;
    assert!(
        !detail.contains("claude"),
        "all-proven agent must be omitted from DETAIL:\n{detail}"
    );
    assert!(
        !detail.contains("testbot"),
        "all-untested agent must be omitted from DETAIL:\n{detail}"
    );
    assert!(
        !detail.contains("● ") && !detail.contains("? "),
        "DETAIL must omit Ok and Untested cells:\n{detail}"
    );
    assert!(
        detail.contains("◐ proven: subagents.child_appears_at_start"),
        "{detail}"
    );
    assert!(
        detail.contains("– no surface: account.subscription_plan"),
        "{detail}"
    );
    assert!(
        detail.contains("✗ unsupported: subagents.child_appears_at_start"),
        "{detail}"
    );

    let deepseek_pos = detail.find("deepseek").expect("deepseek section");
    let amp_pos = detail.find("amp").expect("amp section");
    assert!(
        deepseek_pos < amp_pos,
        "detail keeps agent order:\n{detail}"
    );
}

#[test]
fn human_report_omits_detail_when_every_cell_is_ok_or_untested() {
    let report = CoverageReport {
        adapters: &[],
        features: CoverageMatrix {
            agents: vec!["claude".to_owned(), "testbot".to_owned()],
            rows: vec![GridRow {
                label: "Live status".to_owned(),
                group: Some("Observability".to_owned()),
                cells: vec![
                    cell_of(GridCellState::Ok, "proven: state.turn_starts"),
                    cell_of(GridCellState::Untested, "untested: plugin adapter"),
                ],
            }],
        },
        capabilities: CoverageMatrix {
            agents: Vec::new(),
            rows: Vec::new(),
        },
        coverage: None,
        hooks_matrix: None,
    };

    let out = strip(|w| render_human(&report, w));
    assert!(!out.contains("DETAIL"), "unexpected empty DETAIL:\n{out}");
}

#[test]
fn human_report_renders_support_levels_before_feature_grids_unchanged() {
    use rimz::agents::{AreaProgress, MissingElement, MissingOutcome};

    let progress = |s: usize| ProgressByArea {
        state: AreaProgress {
            supplied: s,
            applicable: 39,
        },
        live_figures: AreaProgress {
            supplied: 1,
            applicable: 15,
        },
        history: AreaProgress {
            supplied: 0,
            applicable: 14,
        },
        account: AreaProgress {
            supplied: 0,
            applicable: 14,
        },
        asks: AreaProgress {
            supplied: 2,
            applicable: 15,
        },
        subagents: AreaProgress {
            supplied: 0,
            applicable: 11,
        },
        control: AreaProgress {
            supplied: 5,
            applicable: 13,
        },
        launch: AreaProgress {
            supplied: 19,
            applicable: 20,
        },
    };
    let make_features = || CoverageMatrix {
        agents: vec!["claude".to_owned(), "amp".to_owned()],
        rows: vec![GridRow {
            label: "Live status".to_owned(),
            group: Some("Observability".to_owned()),
            cells: vec![
                cell_of(GridCellState::Ok, "proven: state.turn_starts"),
                cell_of(GridCellState::Untested, "untested: state.turn_starts"),
            ],
        }],
    };
    let without_levels = CoverageReport {
        adapters: &[],
        features: make_features(),
        capabilities: CoverageMatrix {
            agents: Vec::new(),
            rows: Vec::new(),
        },
        coverage: None,
        hooks_matrix: None,
    };
    let adapters = [
        AdapterSupport {
            kind: "claude".to_owned(),
            tested_version: Some("2.1.296".to_owned()),
            level: SupportLevel::Full,
            missing: Vec::new(),
            progress: progress(39),
        },
        AdapterSupport {
            kind: "codex".to_owned(),
            tested_version: Some("0.163.0".to_owned()),
            level: SupportLevel::Usable,
            missing: Vec::new(),
            progress: progress(2),
        },
        AdapterSupport {
            kind: "amp".to_owned(),
            tested_version: None,
            level: SupportLevel::NotYetUsable,
            missing: vec![
                MissingElement {
                    id: "state.turn_starts".to_owned(),
                    outcome: MissingOutcome::Untested,
                },
                MissingElement {
                    id: "deliver.interrupt".to_owned(),
                    outcome: MissingOutcome::Unsupported,
                },
            ],
            progress: progress(0),
        },
    ];
    let report = CoverageReport {
        adapters: &adapters,
        features: make_features(),
        capabilities: CoverageMatrix {
            agents: Vec::new(),
            rows: Vec::new(),
        },
        coverage: None,
        hooks_matrix: None,
    };

    let baseline = strip(|w| render_human(&without_levels, w));
    let out = strip(|w| render_human(&report, w));

    let header_pos = out.find("RimZ coverage").expect("header");
    let levels_pos = out.find("SUPPORT LEVELS").expect("support levels section");
    let missing_pos = out
        .find("MISSING FOR USABLE")
        .expect("missing for usable section");
    let grid_pos = out.find("WHAT EACH AGENT GIVES YOU").expect("feature grid");
    assert!(
        header_pos < levels_pos && levels_pos < missing_pos && missing_pos < grid_pos,
        "section order wrong:\n{out}"
    );

    for needle in [
        "claude",
        "2.1.296",
        "Full",
        "39/39",
        "codex",
        "0.163.0",
        "Usable",
        "2/39",
        "amp",
        "none",
        "not yet Usable",
        "0/39",
        "19/20",
        "state.turn_starts (untested)",
        "deliver.interrupt (unsupported)",
    ] {
        assert!(out.contains(needle), "missing `{needle}`:\n{out}");
    }

    let baseline_tail = baseline
        .split_once("WHAT EACH AGENT GIVES YOU")
        .expect("baseline grid")
        .1;
    let out_tail = out
        .split_once("WHAT EACH AGENT GIVES YOU")
        .expect("rendered grid")
        .1;
    assert_eq!(out_tail, baseline_tail);
}
