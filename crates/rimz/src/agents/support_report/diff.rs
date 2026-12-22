use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{ElementOutcome, VersionReport, build_report};
use crate::agents::samples::{LoadedSample, corpus_adapter_from, corpus_dir};
use crate::agents::support_catalog::Area;
use crate::agents::support_levels::{AdapterSupport, AreaProgress, ProgressByArea, SupportLevel};

const SUPPORT_DIFF_ENV: &str = "RIMZ_SUPPORT_DIFF";

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DiffToTarget {
    Version { version: String },
    Dir { path: PathBuf },
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct DiffSpec {
    adapter: String,
    from: String,
    to: DiffToTarget,
}

#[derive(Debug, PartialEq, Eq)]
struct SideSummary {
    version: String,
    source: String,
    scenario_count: usize,
    unmet_scenarios: Vec<(String, usize)>,
    support: AdapterSupport,
}

#[derive(Debug, PartialEq, Eq)]
struct ElementChange {
    id: &'static str,
    scenario: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
struct SupportDiff {
    adapter: String,
    from: SideSummary,
    to: SideSummary,
    gained: Vec<ElementChange>,
    lost: Vec<ElementChange>,
}

impl SupportDiff {
    fn has_losses(&self) -> bool {
        !self.lost.is_empty()
    }
}

fn parse_diff_env(raw: Option<&str>) -> Result<DiffSpec, String> {
    let raw = raw
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            format!(
                "{SUPPORT_DIFF_ENV} is unset or empty; invoke via `cargo xtask support-diff \
                 <adapter> --from <version> --to <version|dir>`"
            )
        })?;
    serde_json::from_str(raw)
        .map_err(|err| format!("invalid {SUPPORT_DIFF_ENV} payload `{raw}`: {err}"))
}

fn load_corpus_version(
    corpus_root: &Path,
    adapter: &str,
    version: &str,
) -> Result<Vec<LoadedSample>, String> {
    let loaded: Vec<LoadedSample> = corpus_adapter_from(corpus_root, adapter)
        .map_err(|err| err.to_string())?
        .into_iter()
        .filter(|entry| entry.sample.version == version)
        .collect();
    if loaded.is_empty() {
        return Err(format!(
            "no samples found for {adapter}/{version} under {}",
            corpus_root.display()
        ));
    }
    Ok(loaded)
}

fn load_to_dir(dir: &Path, adapter: &str) -> Result<(String, Vec<LoadedSample>), String> {
    let loaded = corpus_adapter_from(dir, adapter).map_err(|err| err.to_string())?;
    let versions: BTreeSet<String> = loaded
        .iter()
        .map(|entry| entry.sample.version.clone())
        .collect();
    if versions.len() > 1 {
        let found: Vec<&str> = versions.iter().map(String::as_str).collect();
        return Err(format!(
            "--to directory {} contains multiple versions for adapter `{adapter}` ({}); \
             expected exactly one version",
            dir.display(),
            found.join(", ")
        ));
    }
    let Some(version) = versions.into_iter().next() else {
        return Err(format!(
            "--to directory {} contains no samples for adapter `{adapter}`; expected \
             `<dir>/{adapter}/<version>/<scenario>.json`",
            dir.display()
        ));
    };
    Ok((version, loaded))
}

fn replay_side(
    adapter: &str,
    expected_version: &str,
    source: String,
    loaded: &[LoadedSample],
) -> Result<(SideSummary, VersionReport), String> {
    let report = build_report(loaded)?;
    let adapter_report = report
        .adapters
        .into_iter()
        .find(|entry| entry.summary.kind == adapter)
        .ok_or_else(|| format!("unknown adapter `{adapter}`"))?;
    let mut versions = adapter_report.versions.into_iter();
    let version_report = versions.next().ok_or_else(|| {
        format!("no replayed version produced for {adapter} ({expected_version}) from {source}")
    })?;
    if versions.next().is_some() {
        return Err(format!(
            "expected exactly one version for {adapter} from {source}, found multiple"
        ));
    }
    if version_report.version != expected_version {
        return Err(format!(
            "expected version `{expected_version}` for {adapter} from {source}, replayed `{}`",
            version_report.version
        ));
    }
    let scenario_count = version_report.scenarios.len();
    let unmet_scenarios = version_report
        .scenarios
        .iter()
        .filter(|scenario| !scenario.unmet.is_empty())
        .map(|scenario| (scenario.scenario.clone(), scenario.unmet.len()))
        .collect();
    let summary = SideSummary {
        version: version_report.version.clone(),
        source,
        scenario_count,
        unmet_scenarios,
        support: adapter_report.summary,
    };
    Ok((summary, version_report))
}

fn diff_versions(
    adapter: &str,
    from_version: &str,
    from_loaded: &[LoadedSample],
    to_version: &str,
    to_source: String,
    to_loaded: &[LoadedSample],
) -> Result<SupportDiff, String> {
    let (from, from_report) = replay_side(adapter, from_version, "corpus".to_owned(), from_loaded)?;
    let (to, to_report) = replay_side(adapter, to_version, to_source, to_loaded)?;

    let mut gained = Vec::new();
    let mut lost = Vec::new();
    for ((from_id, from_outcome), (to_id, to_outcome)) in
        from_report.elements.0.iter().zip(&to_report.elements.0)
    {
        debug_assert_eq!(from_id, to_id);
        match (from_outcome, to_outcome) {
            (ElementOutcome::Observed { .. }, ElementOutcome::Observed { .. }) => {}
            (_, ElementOutcome::Observed { scenario, .. }) => {
                gained.push(ElementChange {
                    id: to_id,
                    scenario,
                });
            }
            (ElementOutcome::Observed { scenario, .. }, _) => {
                lost.push(ElementChange {
                    id: from_id,
                    scenario,
                });
            }
            _ => {}
        }
    }

    Ok(SupportDiff {
        adapter: adapter.to_owned(),
        from,
        to,
        gained,
        lost,
    })
}

fn run_diff(corpus_root: &Path, spec: &DiffSpec) -> Result<SupportDiff, String> {
    let from_loaded = load_corpus_version(corpus_root, &spec.adapter, &spec.from)?;
    let (to_version, to_source, to_loaded) = match &spec.to {
        DiffToTarget::Version { version } => (
            version.clone(),
            "corpus".to_owned(),
            load_corpus_version(corpus_root, &spec.adapter, version)?,
        ),
        DiffToTarget::Dir { path } => {
            let (version, loaded) = load_to_dir(path, &spec.adapter)?;
            (version, path.display().to_string(), loaded)
        }
    };
    diff_versions(
        &spec.adapter,
        &spec.from,
        &from_loaded,
        &to_version,
        to_source,
        &to_loaded,
    )
}

const fn support_level_label(level: SupportLevel) -> &'static str {
    match level {
        SupportLevel::Full => "Full",
        SupportLevel::Usable => "Usable",
        SupportLevel::NotYetUsable => "not yet Usable",
    }
}

const fn area_progress(progress: ProgressByArea, area: Area) -> AreaProgress {
    match area {
        Area::State => progress.state,
        Area::LiveFigures => progress.live_figures,
        Area::History => progress.history,
        Area::Account => progress.account,
        Area::Asks => progress.asks,
        Area::Subagents => progress.subagents,
        Area::Control => progress.control,
        Area::Launch => progress.launch,
    }
}

fn render_unmet(side: &str, unmet: &[(String, usize)], out: &mut String) {
    if unmet.is_empty() {
        return;
    }
    let list: Vec<String> = unmet
        .iter()
        .map(|(scenario, count)| format!("{scenario} ({count})"))
        .collect();
    let _ = writeln!(out, "  unmet checkpoints ({side}): {}", list.join(", "));
}

fn format_side_level(support: &AdapterSupport) -> String {
    if support.missing.is_empty() {
        return support_level_label(support.level).to_owned();
    }
    let missing: Vec<&str> = support
        .missing
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    format!(
        "{} (missing: {})",
        support_level_label(support.level),
        missing.join(", ")
    )
}

fn render_diff(diff: &SupportDiff) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "support-diff: {}", diff.adapter);
    let _ = writeln!(
        out,
        "  from: {} ({}, {} scenarios)",
        diff.from.version, diff.from.source, diff.from.scenario_count
    );
    let _ = writeln!(
        out,
        "  to:   {} ({}, {} scenarios)",
        diff.to.version, diff.to.source, diff.to.scenario_count
    );
    render_unmet("from", &diff.from.unmet_scenarios, &mut out);
    render_unmet("to", &diff.to.unmet_scenarios, &mut out);

    let _ = writeln!(out);
    let _ = writeln!(out, "level:");
    let _ = writeln!(out, "  from: {}", format_side_level(&diff.from.support));
    let _ = writeln!(out, "  to:   {}", format_side_level(&diff.to.support));

    let _ = writeln!(out);
    let _ = writeln!(out, "progress:");
    for area in Area::ALL {
        let from_area = area_progress(diff.from.support.progress, area);
        let to_area = area_progress(diff.to.support.progress, area);
        let delta = match to_area.supplied.cmp(&from_area.supplied) {
            std::cmp::Ordering::Greater => {
                format!(" (+{})", to_area.supplied - from_area.supplied)
            }
            std::cmp::Ordering::Less => format!(" (-{})", from_area.supplied - to_area.supplied),
            std::cmp::Ordering::Equal => String::new(),
        };
        let _ = writeln!(
            out,
            "  {:<14} {}/{} -> {}/{}{delta}",
            area.id(),
            from_area.supplied,
            from_area.applicable,
            to_area.supplied,
            to_area.applicable
        );
    }

    let _ = writeln!(out);
    if diff.gained.is_empty() {
        let _ = writeln!(out, "gained (0): none");
    } else {
        let _ = writeln!(out, "gained ({}):", diff.gained.len());
        for change in &diff.gained {
            let _ = writeln!(out, "  + {} (scenario: {})", change.id, change.scenario);
        }
    }

    let _ = writeln!(out);
    if diff.lost.is_empty() {
        let _ = writeln!(out, "lost (0): none");
    } else {
        let _ = writeln!(out, "lost ({}):", diff.lost.len());
        for change in &diff.lost {
            let _ = writeln!(out, "  - {} (scenario: {})", change.id, change.scenario);
        }
    }

    out
}

fn exit_error(diff: &SupportDiff) -> Result<(), String> {
    if diff.has_losses() {
        return Err(format!(
            "support-diff: {} element(s) lost for {} ({} -> {})",
            diff.lost.len(),
            diff.adapter,
            diff.from.version,
            diff.to.version
        ));
    }
    Ok(())
}

#[expect(
    clippy::print_stdout,
    reason = "cargo xtask support-diff streams its diff report to stdout"
)]
fn write_report_stdout(rendered: &str) {
    print!("{rendered}");
    let _ = io::stdout().flush();
}

#[ignore]
#[test]
fn run_support_diff_from_env() {
    let raw = std::env::var(SUPPORT_DIFF_ENV).ok();
    let spec = parse_diff_env(raw.as_deref()).unwrap_or_else(|err| panic!("{err}"));
    let diff = run_diff(&corpus_dir(), &spec).unwrap_or_else(|err| panic!("{err}"));
    write_report_stdout(&render_diff(&diff));
    exit_error(&diff).unwrap_or_else(|err| panic!("{err}"));
}

#[test]
fn support_diff_antigravity_1_5_25_to_1_5_29_reports_gains_and_no_loss() {
    let spec = DiffSpec {
        adapter: "antigravity".to_owned(),
        from: "1.5.25".to_owned(),
        to: DiffToTarget::Version {
            version: "1.5.29".to_owned(),
        },
    };
    let diff = run_diff(&corpus_dir(), &spec).expect("antigravity 1.5.25 -> 1.5.29 diff succeeds");

    assert_eq!(diff.adapter, "antigravity");
    assert_eq!(diff.from.version, "1.5.25");
    assert_eq!(diff.to.version, "1.5.29");
    assert_eq!(diff.from.scenario_count, 5);
    assert!(diff.to.scenario_count > diff.from.scenario_count);
    assert!(diff.from.unmet_scenarios.is_empty());
    assert!(diff.to.unmet_scenarios.is_empty());
    assert_eq!(diff.from.support.level, SupportLevel::Usable);
    assert_eq!(diff.to.support.level, SupportLevel::Usable);
    assert!(diff.lost.is_empty());
    assert!(!diff.has_losses());
    assert!(exit_error(&diff).is_ok());
    assert!(
        diff.gained.len() >= 33,
        "expected at least 33 gained elements, got {}",
        diff.gained.len()
    );
    assert!(
        diff.gained
            .iter()
            .all(|change| !change.id.is_empty() && !change.scenario.is_empty())
    );
    assert!(
        diff.gained
            .iter()
            .any(|change| change.scenario == "tool_progress"),
        "expected an element proven by tool_progress: {:?}",
        diff.gained
    );
    assert!(
        diff.to.support.progress.state.supplied > diff.from.support.progress.state.supplied,
        "state area supplied count should grow"
    );

    let rendered = render_diff(&diff);
    let lines: Vec<&str> = rendered.lines().collect();
    assert!(lines.contains(&"support-diff: antigravity"), "{rendered}");
    assert!(
        lines.contains(&"  from: 1.5.25 (corpus, 5 scenarios)"),
        "{rendered}"
    );
    assert!(lines.contains(&"  from: Usable"), "{rendered}");
    assert!(lines.contains(&"  to:   Usable"), "{rendered}");
    assert!(
        lines.contains(&"  state          5/42 -> 18/42 (+13)"),
        "{rendered}"
    );
    assert!(
        lines.contains(&"  account        0/14 -> 7/14 (+7)"),
        "{rendered}"
    );
    assert!(
        lines.contains(&"  launch         12/20 -> 12/20"),
        "{rendered}"
    );
    for area in Area::ALL {
        let from_area = area_progress(diff.from.support.progress, area);
        let to_area = area_progress(diff.to.support.progress, area);
        let expected_prefix = format!(
            "  {:<14} {}/{} -> {}/{}",
            area.id(),
            from_area.supplied,
            from_area.applicable,
            to_area.supplied,
            to_area.applicable
        );
        assert!(
            lines.iter().any(|line| line.starts_with(&expected_prefix)),
            "missing progress row `{expected_prefix}` in:\n{rendered}"
        );
    }
    let gained_header = format!("gained ({}):", diff.gained.len());
    assert!(lines.contains(&gained_header.as_str()), "{rendered}");
    assert!(lines.contains(&"lost (0): none"), "{rendered}");
    for change in &diff.gained {
        let expected = format!("  + {} (scenario: {})", change.id, change.scenario);
        assert!(
            lines.contains(&expected.as_str()),
            "missing gained line `{expected}` in:\n{rendered}"
        );
    }
}

#[test]
fn support_diff_antigravity_1_5_29_to_1_5_25_reports_losses() {
    let forward = run_diff(
        &corpus_dir(),
        &DiffSpec {
            adapter: "antigravity".to_owned(),
            from: "1.5.25".to_owned(),
            to: DiffToTarget::Version {
                version: "1.5.29".to_owned(),
            },
        },
    )
    .expect("forward diff succeeds");
    let reverse = run_diff(
        &corpus_dir(),
        &DiffSpec {
            adapter: "antigravity".to_owned(),
            from: "1.5.29".to_owned(),
            to: DiffToTarget::Version {
                version: "1.5.25".to_owned(),
            },
        },
    )
    .expect("reverse diff succeeds");

    assert_eq!(reverse.from.support.level, SupportLevel::Usable);
    assert_eq!(reverse.to.support.level, SupportLevel::Usable);
    assert!(reverse.gained.is_empty());
    assert_eq!(reverse.lost, forward.gained);
    assert!(reverse.has_losses());
    let err = exit_error(&reverse).expect_err("lost elements must trigger non-zero exit path");
    assert_eq!(
        err,
        format!(
            "support-diff: {} element(s) lost for antigravity (1.5.29 -> 1.5.25)",
            reverse.lost.len()
        )
    );

    let rendered = render_diff(&reverse);
    let lines: Vec<&str> = rendered.lines().collect();
    assert!(
        lines.contains(&"  state          18/42 -> 5/42 (-13)"),
        "{rendered}"
    );
    assert!(lines.contains(&"gained (0): none"), "{rendered}");
    let lost_header = format!("lost ({}):", reverse.lost.len());
    assert!(lines.contains(&lost_header.as_str()), "{rendered}");
    for change in &reverse.lost {
        let expected = format!("  - {} (scenario: {})", change.id, change.scenario);
        assert!(
            lines.contains(&expected.as_str()),
            "missing lost line `{expected}` in:\n{rendered}"
        );
    }
}

#[test]
fn support_diff_allows_same_version_recapture_from_external_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let src_dir = corpus_dir().join("antigravity/1.5.25");
    let dst_dir = tmp.path().join("antigravity/1.5.25");
    std::fs::create_dir_all(&dst_dir).unwrap();
    for entry in std::fs::read_dir(&src_dir).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), dst_dir.join(entry.file_name())).unwrap();
    }

    std::fs::write(tmp.path().join("capture.log"), "unrelated root log\n").unwrap();
    let other_dst = tmp.path().join("codex/0.1.0");
    std::fs::create_dir_all(&other_dst).unwrap();
    std::fs::write(other_dst.join("turn_starts.json"), "{not valid json").unwrap();

    let identical = run_diff(
        &corpus_dir(),
        &DiffSpec {
            adapter: "antigravity".to_owned(),
            from: "1.5.25".to_owned(),
            to: DiffToTarget::Dir {
                path: tmp.path().to_path_buf(),
            },
        },
    )
    .expect("same-version recapture diff succeeds");
    assert_eq!(identical.from.version, "1.5.25");
    assert_eq!(identical.to.version, "1.5.25");
    assert!(identical.gained.is_empty());
    assert!(identical.lost.is_empty());
    assert!(exit_error(&identical).is_ok());

    std::fs::remove_file(dst_dir.join("context_fill.json")).unwrap();
    let regressed = run_diff(
        &corpus_dir(),
        &DiffSpec {
            adapter: "antigravity".to_owned(),
            from: "1.5.25".to_owned(),
            to: DiffToTarget::Dir {
                path: tmp.path().to_path_buf(),
            },
        },
    )
    .expect("same-version recapture with dropped scenario still diffs");
    assert_eq!(regressed.from.support.level, SupportLevel::Usable);
    assert_eq!(regressed.to.support.level, SupportLevel::NotYetUsable);
    assert!(
        regressed
            .to
            .support
            .missing
            .iter()
            .any(|entry| entry.id == "live_figures.context_fill"),
        "expected missing usable element live_figures.context_fill: {:?}",
        regressed.to.support.missing
    );
    assert!(regressed.gained.is_empty());
    assert!(!regressed.lost.is_empty());
    assert!(
        regressed
            .lost
            .iter()
            .all(|change| change.scenario == "context_fill"),
        "only context_fill elements should be lost: {:?}",
        regressed.lost
    );
    let err = exit_error(&regressed).expect_err("regressed recapture must fail");
    assert_eq!(
        err,
        format!(
            "support-diff: {} element(s) lost for antigravity (1.5.25 -> 1.5.25)",
            regressed.lost.len()
        )
    );
    let rendered = render_diff(&regressed);
    let lines: Vec<&str> = rendered.lines().collect();
    assert!(lines.contains(&"  from: Usable"), "{rendered}");
    assert!(
        lines.contains(&"  to:   not yet Usable (missing: live_figures.context_fill)"),
        "{rendered}"
    );
}

#[test]
fn support_diff_rejects_empty_multi_version_and_ill_shaped_external_dir() {
    let empty = tempfile::tempdir().unwrap();
    let err = load_to_dir(empty.path(), "antigravity").unwrap_err();
    assert_eq!(
        err,
        format!(
            "--to directory {} contains no samples for adapter `antigravity`; expected \
             `<dir>/antigravity/<version>/<scenario>.json`",
            empty.path().display()
        )
    );

    let multi = tempfile::tempdir().unwrap();
    for version in ["1.5.25", "1.5.29"] {
        let dst = multi.path().join("antigravity").join(version);
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::copy(
            corpus_dir()
                .join("antigravity")
                .join(version)
                .join("turn_starts.json"),
            dst.join("turn_starts.json"),
        )
        .unwrap();
    }
    let err = load_to_dir(multi.path(), "antigravity").unwrap_err();
    assert_eq!(
        err,
        format!(
            "--to directory {} contains multiple versions for adapter `antigravity` \
             (1.5.25, 1.5.29); expected exactly one version",
            multi.path().display()
        )
    );

    let shallow = tempfile::tempdir().unwrap();
    let shallow_adapter = shallow.path().join("antigravity");
    std::fs::create_dir_all(&shallow_adapter).unwrap();
    let shallow_file = shallow_adapter.join("turn_starts.json");
    std::fs::copy(
        corpus_dir().join("antigravity/1.5.25/turn_starts.json"),
        &shallow_file,
    )
    .unwrap();
    let err = load_to_dir(shallow.path(), "antigravity").unwrap_err();
    assert_eq!(
        err,
        format!(
            "{}: expected layout `<adapter>/<version>/<scenario>.json`",
            shallow_file.display()
        )
    );
}
