use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{runner, source_files};

use super::modules::{Boundary, module_for_path};
use super::sources::Source;
use super::syntax::FileSyntax;

const WARN_CYCLOMATIC: f64 = 10.0;
const WARN_COGNITIVE: f64 = 15.0;
const WARN_SLOC: f64 = 60.0;
const HIGH_CYCLOMATIC: f64 = 15.0;
const HIGH_COGNITIVE: f64 = 25.0;
const HIGH_SLOC: f64 = 100.0;
const CRITICAL_CYCLOMATIC: f64 = 25.0;
const CRITICAL_COGNITIVE: f64 = 50.0;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct FunctionMetric {
    pub(super) module: String,
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) line: u64,
    pub(super) cyclomatic: f64,
    pub(super) cognitive: f64,
    pub(super) sloc: f64,
    pub(super) score: f64,
}

#[derive(Debug)]
pub(super) struct MetricsReport {
    pub(super) module_scores: BTreeMap<String, f64>,
    pub(super) functions: Vec<FunctionMetric>,
}

#[derive(Debug, Deserialize)]
struct Space {
    name: String,
    kind: String,
    start_line: u64,
    #[serde(default)]
    spaces: Vec<Space>,
    metrics: Metrics,
}

#[derive(Debug, Deserialize)]
struct Metrics {
    cyclomatic: MetricSum,
    cognitive: MetricSum,
    loc: LocMetrics,
}

#[derive(Debug, Deserialize)]
struct MetricSum {
    sum: f64,
}

#[derive(Debug, Deserialize)]
struct LocMetrics {
    sloc: f64,
}

pub(super) fn analyze(
    root: &Path,
    scope: &Path,
    sources: &[Source],
    syntax_files: &[FileSyntax],
) -> Result<MetricsReport> {
    ensure_prerequisite()?;
    let files = sources
        .iter()
        .filter(|source| source.is_production())
        .map(|source| root.join(&source.path))
        .collect::<Vec<_>>();
    if files.is_empty() {
        bail!("no tracked Rust files under `{}`", scope.display());
    }
    let output_dir = tempfile::tempdir().context("creating Atlas complexity output")?;
    let mut command_args = vec![
        OsString::from("-m"),
        OsString::from("-l"),
        OsString::from("rust"),
        OsString::from("-O"),
        OsString::from("json"),
        OsString::from("-o"),
        output_dir.path().as_os_str().to_owned(),
    ];
    for file in &files {
        let relative = file
            .strip_prefix(root)
            .with_context(|| format!("making {} root-relative", file.display()))?;
        command_args.push(OsString::from("-p"));
        command_args.push(relative.as_os_str().to_owned());
    }
    runner::run(root, "rust-code-analysis-cli", command_args)?;

    read_report(output_dir.path(), scope, syntax_files)
}

fn read_report(
    output_dir: &Path,
    scope: &Path,
    syntax_files: &[FileSyntax],
) -> Result<MetricsReport> {
    let mut json_files = Vec::new();
    walk_json_files(output_dir, &mut json_files)?;
    let mut functions = Vec::new();
    for json_file in json_files {
        let raw = fs::read_to_string(&json_file)
            .with_context(|| format!("reading {}", json_file.display()))?;
        let space: Space = serde_json::from_str(&raw)
            .with_context(|| format!("parsing {}", json_file.display()))?;
        let relative_json = json_file
            .strip_prefix(output_dir)
            .with_context(|| format!("making {} report-relative", json_file.display()))?;
        let mut path = relative_json.to_path_buf();
        if path.extension().and_then(OsStr::to_str) != Some("json") {
            continue;
        }
        path.set_extension("");
        if source_files::is_test_file(&path) {
            continue;
        }
        let file_syntax = syntax_files.iter().find(|file| file.path == path);
        collect_functions(&space, &path, scope, file_syntax, &mut functions);
    }
    let mut module_scores = BTreeMap::<String, f64>::new();
    for function in &functions {
        *module_scores.entry(function.module.clone()).or_default() += function.score;
    }
    functions.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.path.cmp(&right.path))
            .then_with(|| left.line.cmp(&right.line))
    });
    Ok(MetricsReport {
        module_scores,
        functions,
    })
}

pub(super) fn analyze_snapshot(
    sources: &[Source],
    syntax_files: &[FileSyntax],
    paths: &[PathBuf],
) -> Result<MetricsReport> {
    let sources = sources
        .iter()
        .filter(|source| {
            source.is_production()
                && paths
                    .iter()
                    .any(|path| Boundary::new(path).covers(&source.path))
        })
        .cloned()
        .collect::<Vec<_>>();
    if sources.is_empty() {
        return Ok(MetricsReport {
            module_scores: BTreeMap::new(),
            functions: Vec::new(),
        });
    }
    let root = tempfile::tempdir().context("creating Atlas complexity snapshot")?;
    for source in &sources {
        let path = root.path().join(&source.path);
        fs::create_dir_all(path.parent().context("snapshot source has no parent")?)?;
        fs::write(&path, &source.text)
            .with_context(|| format!("materializing {}", source.path.display()))?;
    }
    analyze(root.path(), Path::new("."), &sources, syntax_files)
}

fn ensure_prerequisite() -> Result<()> {
    let status = Command::new("rust-code-analysis-cli")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => Ok(()),
        _ => bail!(
            "rust-code-analysis-cli is not installed\n\nInstall the atlas complexity prerequisite:\n  cargo install rust-code-analysis-cli --locked"
        ),
    }
}

fn walk_json_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries = fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            walk_json_files(&path, files)?;
        } else if path.extension().and_then(OsStr::to_str) == Some("json") {
            files.push(path);
        }
    }
    Ok(())
}

fn collect_functions(
    space: &Space,
    path: &Path,
    scope: &Path,
    file_syntax: Option<&FileSyntax>,
    output: &mut Vec<FunctionMetric>,
) {
    if matches!(space.kind.as_str(), "function" | "closure") {
        if file_syntax.is_some_and(|file| file.cfg_kind_at(space.start_line as usize).is_some()) {
            return;
        }
        let cyclomatic = space.metrics.cyclomatic.sum;
        let cognitive = space.metrics.cognitive.sum;
        let sloc = space.metrics.loc.sloc;
        let score = score(cyclomatic, cognitive, sloc);
        output.push(FunctionMetric {
            module: module_for_path(path, scope),
            path: path.to_path_buf(),
            name: space.name.clone(),
            line: space.start_line,
            cyclomatic,
            cognitive,
            sloc,
            score,
        });
        return;
    }
    for child in &space.spaces {
        collect_functions(child, path, scope, file_syntax, output);
    }
}

fn score(cyclomatic: f64, cognitive: f64, sloc: f64) -> f64 {
    let severity_multiplier = if cognitive > CRITICAL_COGNITIVE
        || (cognitive > WARN_COGNITIVE && cyclomatic > CRITICAL_CYCLOMATIC)
    {
        4.0
    } else if cognitive > HIGH_COGNITIVE
        || (cognitive > WARN_COGNITIVE && cyclomatic > HIGH_CYCLOMATIC)
        || sloc > HIGH_SLOC
    {
        2.0
    } else {
        0.0
    };
    let cyclomatic_overrun = if cognitive > WARN_COGNITIVE {
        over_threshold(cyclomatic, WARN_CYCLOMATIC)
    } else {
        0.0
    };
    severity_multiplier
        * (over_threshold(cognitive, WARN_COGNITIVE)
            + 0.5 * cyclomatic_overrun
            + 0.25 * over_threshold(sloc, WARN_SLOC))
}

fn over_threshold(value: f64, threshold: f64) -> f64 {
    (value / threshold - 1.0).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metric_sum(sum: u64) -> MetricSum {
        MetricSum { sum: sum as f64 }
    }

    fn metrics(cyclomatic: u64, cognitive: u64, sloc: u64) -> Metrics {
        Metrics {
            cyclomatic: metric_sum(cyclomatic),
            cognitive: metric_sum(cognitive),
            loc: LocMetrics { sloc: sloc as f64 },
        }
    }

    fn space(
        name: &str,
        kind: &str,
        start_line: u64,
        cyclomatic: u64,
        cognitive: u64,
        sloc: u64,
        spaces: Vec<Space>,
    ) -> Space {
        Space {
            name: name.to_owned(),
            kind: kind.to_owned(),
            start_line,
            spaces,
            metrics: metrics(cyclomatic, cognitive, sloc),
        }
    }

    #[test]
    fn directory_creation_order_does_not_change_cx_accumulation() {
        let cx = |order: &[(&str, u64)]| {
            let root = tempfile::tempdir().unwrap();
            for (name, cognitive) in order {
                fs::write(
                    root.path().join(format!("{name}.json")),
                    format!(r#"{{"name":"run","kind":"function","start_line":1,"metrics":{{"cyclomatic":{{"sum":30}},"cognitive":{{"sum":{cognitive}}},"loc":{{"sloc":80}}}}}}"#),
                ).unwrap();
            }
            let mut files = Vec::new();
            walk_json_files(root.path(), &mut files).unwrap();
            assert_eq!(
                files
                    .iter()
                    .map(|file| file.file_stem().unwrap().to_str().unwrap())
                    .collect::<Vec<_>>(),
                ["a", "b", "c"]
            );
            let mut functions = Vec::new();
            for file in files {
                let space = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
                collect_functions(
                    &space,
                    Path::new("src/demo.rs"),
                    Path::new("src"),
                    None,
                    &mut functions,
                );
            }
            functions.iter().map(|function| function.score).sum::<f64>()
        };
        let files = [("a", 1_000_000_000_000_000_000), ("b", 70), ("c", 70)];
        assert_eq!(cx(&files), cx(&[files[2], files[1], files[0]]));
    }

    #[test]
    fn calibrated_score_ignores_low_cognitive_cyclomatic_noise() {
        assert_eq!(score(50.0, 5.0, 20.0), 0.0);
        assert!(score(30.0, 60.0, 120.0) > 0.0);
    }

    #[test]
    fn score_uses_strict_severity_boundaries() {
        assert_eq!(score(10.0, 15.0, 60.0), 0.0);
        assert_eq!(score(15.0, 25.0, 100.0), 0.0);
        assert!(score(16.0, 25.0, 100.0) > 0.0);
        let high_boundary = score(25.0, 50.0, 100.0);
        let critical = score(26.0, 50.0, 100.0);
        assert!(high_boundary > 0.0);
        assert!(critical > high_boundary);
        assert!(score(1.0, 51.0, 1.0) > 0.0);
        assert!(score(1.0, 1.0, 101.0) > 0.0);
    }

    #[test]
    fn score_weights_overruns_from_warn_thresholds() {
        let expected = 2.0 * (1.0 + 0.25 + 1.0 / 12.0);
        assert!((score(15.0, 30.0, 80.0) - expected).abs() < f64::EPSILON);
        assert_eq!(score(80.0, 1.0, 60.0), 0.0);
        assert_eq!(score(80.0, 1.0, 120.0), 0.5);
    }

    #[test]
    fn collect_functions_keeps_parent_aggregate_and_skips_nested_closures() {
        let root = space(
            "crate",
            "unit",
            1,
            40,
            30,
            80,
            vec![
                space(
                    "outer",
                    "function",
                    10,
                    20,
                    18,
                    40,
                    vec![space("<anonymous>", "closure", 12, 12, 9, 8, vec![])],
                ),
                space("sibling", "function", 30, 3, 2, 5, vec![]),
            ],
        );
        let mut functions = Vec::new();
        collect_functions(
            &root,
            Path::new("src/demo.rs"),
            Path::new("src"),
            None,
            &mut functions,
        );
        assert_eq!(functions.len(), 2);
        assert_eq!(functions[0].name, "outer");
        assert_eq!(functions[0].line, 10);
        assert_eq!(functions[1].name, "sibling");
    }

    #[test]
    fn rust_code_analysis_json_contract_deserializes() {
        let raw = r#"{
            "name": "example.rs",
            "start_line": 1,
            "kind": "unit",
            "spaces": [{
                "name": "parse",
                "start_line": 5,
                "kind": "function",
                "spaces": [],
                "metrics": {
                    "cyclomatic": { "sum": 7 },
                    "cognitive": { "sum": 4 },
                    "loc": { "sloc": 8 }
                }
            }],
            "metrics": {
                "cyclomatic": { "sum": 9 },
                "cognitive": { "sum": 5 },
                "loc": { "sloc": 20 }
            }
        }"#;
        let root: Space = serde_json::from_str(raw).unwrap();
        let mut functions = Vec::new();
        collect_functions(
            &root,
            Path::new("src/example.rs"),
            Path::new("src"),
            None,
            &mut functions,
        );
        assert_eq!(root.metrics.loc.sloc, 20.0);
        assert_eq!(functions.len(), 1);
        assert_eq!(functions[0].name, "parse");
        assert_eq!(functions[0].cyclomatic, 7.0);
        assert_eq!(functions[0].cognitive, 4.0);
        assert_eq!(functions[0].sloc, 8.0);
    }

    #[test]
    fn read_report_aggregates_json_from_isolated_tempdir() {
        let output_dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(output_dir.path().join("src/store")).unwrap();
        fs::write(
            output_dir.path().join("src/store.rs.json"),
            r#"{"name":"store.rs","kind":"unit","start_line":1,"spaces":[{"name":"heavy","kind":"function","start_line":1,"spaces":[],"metrics":{"cyclomatic":{"sum":30},"cognitive":{"sum":60},"loc":{"sloc":120}}},{"name":"test_only","kind":"function","start_line":5,"spaces":[],"metrics":{"cyclomatic":{"sum":30},"cognitive":{"sum":60},"loc":{"sloc":120}}}],"metrics":{"cyclomatic":{"sum":60},"cognitive":{"sum":120},"loc":{"sloc":240}}}"#,
        )
        .unwrap();
        fs::write(
            output_dir.path().join("src/store/tests.rs.json"),
            r#"{"name":"tests.rs","kind":"unit","start_line":1,"spaces":[{"name":"ignored","kind":"function","start_line":1,"spaces":[],"metrics":{"cyclomatic":{"sum":30},"cognitive":{"sum":60},"loc":{"sloc":120}}}],"metrics":{"cyclomatic":{"sum":30},"cognitive":{"sum":60},"loc":{"sloc":120}}}"#,
        )
        .unwrap();
        fs::write(
            output_dir.path().join("src/mux.rs.json"),
            r#"{"name":"mux.rs","kind":"unit","start_line":1,"spaces":[{"name":"medium","kind":"function","start_line":2,"spaces":[],"metrics":{"cyclomatic":{"sum":20},"cognitive":{"sum":30},"loc":{"sloc":80}}}],"metrics":{"cyclomatic":{"sum":20},"cognitive":{"sum":30},"loc":{"sloc":80}}}"#,
        )
        .unwrap();
        let sources = [Source::new(
            "src/store.rs",
            "pub fn heavy() {}\n\n\n#[cfg(test)]\nfn test_only() {}\n",
        )];
        let syntax =
            super::super::syntax::analyze_sources(&sources, &std::collections::BTreeSet::new());

        let report = read_report(output_dir.path(), Path::new("src"), &syntax.files).unwrap();

        assert_eq!(report.functions.len(), 2);
        assert_eq!(report.functions[0].name, "heavy");
        assert_eq!(report.functions[0].path, Path::new("src/store.rs"));
        assert_eq!(report.functions[1].name, "medium");
        assert_eq!(report.functions[1].path, Path::new("src/mux.rs"));
        assert!(report.module_scores["store"] > report.module_scores["mux"]);
    }
}
