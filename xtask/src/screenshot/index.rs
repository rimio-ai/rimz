//! Scenario discovery, `index.jsonl` loading, and `--window` / `--every` frame selection.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::ansi::{Grid, parse_ansi};
use super::svg::{RenderedSvg, render_grid_to_svg};

/// One row of a `sidebar play --frames` `index.jsonl` file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(super) struct IndexRow {
    pub(super) t_ms: u64,
    pub(super) label: String,
    pub(super) key: bool,
    pub(super) ansi: Option<String>,
}

/// Inclusive scenario time window in milliseconds (`start_ms <= t_ms <= end_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TimeWindow {
    pub(super) start_ms: u64,
    pub(super) end_ms: u64,
}

/// A selected ANSI frame with its index metadata and rendered standalone SVG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RenderedFrame {
    pub(super) t_ms: u64,
    pub(super) label: String,
    pub(super) key: bool,
    pub(super) ansi_file: String,
    pub(super) rendered: RenderedSvg,
}

impl RenderedFrame {
    pub(super) fn stem(&self) -> &str {
        Path::new(&self.ansi_file)
            .file_stem()
            .and_then(OsStr::to_str)
            .unwrap_or(&self.ansi_file)
    }
}

/// Parse an inclusive `A..B` time window using the `sidebar play --motion` grammar
/// (`6s..9s`, with durations such as `500ms`, `1.5s`, and `1m30s`).
pub(super) fn parse_window(raw: &str) -> Result<TimeWindow> {
    let Some((start_raw, end_raw)) = raw.split_once("..") else {
        bail!(
            "invalid --window value `{raw}`: use a range such as 6s..9s (durations accept 500ms, 1.5s, 1m30s)"
        );
    };
    let start_ms = parse_duration_ms(start_raw).with_context(|| {
        format!("invalid --window value `{raw}`: bad start duration `{start_raw}`")
    })?;
    let end_ms = parse_duration_ms(end_raw)
        .with_context(|| format!("invalid --window value `{raw}`: bad end duration `{end_raw}`"))?;
    if start_ms > end_ms {
        bail!(
            "invalid --window value `{raw}`: range must not decrease (put the earlier time first, e.g. 6s..9s)"
        );
    }
    Ok(TimeWindow { start_ms, end_ms })
}

fn parse_duration_ms(raw: &str) -> Result<u64> {
    let invalid =
        || anyhow::anyhow!("use a whole-millisecond duration such as 500ms, 1.5s, or 1m30s");
    if raw.is_empty() {
        return Err(invalid());
    }
    let mut rest = raw;
    let mut total_ms = 0u64;
    while !rest.is_empty() {
        let whole_len = rest.bytes().take_while(u8::is_ascii_digit).count();
        if whole_len == 0 {
            return Err(invalid());
        }
        let (whole_str, after_whole) = rest.split_at(whole_len);
        let (frac_str, after_num) = if let Some(after_dot) = after_whole.strip_prefix('.') {
            let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
            if frac_len == 0 {
                return Err(invalid());
            }
            let (frac, rem) = after_dot.split_at(frac_len);
            (Some(frac), rem)
        } else {
            (None, after_whole)
        };
        let (scale_ms, rem) = if let Some(rem) = after_num.strip_prefix("ms") {
            (1u64, rem)
        } else if let Some(rem) = after_num.strip_prefix('s') {
            (1_000u64, rem)
        } else if let Some(rem) = after_num.strip_prefix('m') {
            (60_000u64, rem)
        } else {
            return Err(invalid());
        };
        let whole = whole_str
            .parse::<u64>()
            .ok()
            .and_then(|value| value.checked_mul(scale_ms))
            .ok_or_else(invalid)?;
        let fraction = if let Some(frac) = frac_str {
            let trimmed = frac.trim_end_matches('0');
            if trimmed.is_empty() {
                0
            } else {
                let denom = u32::try_from(trimmed.len())
                    .ok()
                    .and_then(|len| 10u128.checked_pow(len))
                    .ok_or_else(invalid)?;
                let numer = trimmed
                    .parse::<u128>()
                    .ok()
                    .and_then(|value| value.checked_mul(u128::from(scale_ms)))
                    .ok_or_else(invalid)?;
                if numer % denom != 0 {
                    return Err(invalid());
                }
                u64::try_from(numer / denom).map_err(|_| invalid())?
            }
        } else {
            0
        };
        total_ms = total_ms
            .checked_add(whole)
            .and_then(|value| value.checked_add(fraction))
            .ok_or_else(invalid)?;
        rest = rem;
    }
    Ok(total_ms)
}

/// Find every scenario directory holding an `index.jsonl` at or under `root`, sorted
/// deterministically by path.
pub(super) fn discover_scenarios(root: &Path) -> Result<Vec<PathBuf>> {
    if !root.is_dir() {
        bail!(
            "frames directory does not exist: {} (run `sidebar play <file.scn> --frames <dir>` first)",
            root.display()
        );
    }
    let mut found = Vec::new();
    collect_scenarios(root, &mut found)?;
    if found.is_empty() {
        bail!(
            "no index.jsonl found under {}: run `sidebar play <file.scn> --frames <dir>` first",
            root.display()
        );
    }
    Ok(found)
}

fn collect_scenarios(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if dir.join("index.jsonl").is_file() {
        out.push(dir.to_path_buf());
    }
    let mut entries = fs::read_dir(dir)
        .with_context(|| format!("reading frame directory {}", dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        if entry.file_type()?.is_dir() {
            collect_scenarios(&entry.path(), out)?;
        }
    }
    Ok(())
}

/// Derive a label for default output filenames from the scenario directory's name.
pub(super) fn scenario_label(base_dir: &Path, scenario_dir: &Path) -> String {
    if let Ok(rel) = scenario_dir.strip_prefix(base_dir) {
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if !parts.is_empty() {
            return parts.join("-");
        }
    }
    scenario_dir
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("scenario")
        .to_owned()
}

/// Read and parse every row of `scenario_dir/index.jsonl`.
pub(super) fn read_index(scenario_dir: &Path) -> Result<Vec<IndexRow>> {
    let index_path = scenario_dir.join("index.jsonl");
    let content = fs::read_to_string(&index_path).with_context(|| {
        format!(
            "reading {}: run `sidebar play <file.scn> --frames <dir>` first",
            index_path.display()
        )
    })?;
    let mut rows = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let line_no = idx + 1;
        let row: IndexRow = serde_json::from_str(line).with_context(|| {
            format!(
                "malformed index row at {}:{line_no}; re-export with `sidebar play --frames`",
                index_path.display()
            )
        })?;
        rows.push(row);
    }
    Ok(rows)
}

/// Select rows with `.ansi` set, filtered by inclusive `--window` and stepped by `--every`.
pub(super) fn select_frames(
    scenario_dir: &Path,
    rows: Vec<IndexRow>,
    window: Option<TimeWindow>,
    every: usize,
) -> Result<Vec<IndexRow>> {
    let step = every.max(1);
    let selected: Vec<IndexRow> = rows
        .into_iter()
        .filter(|row| {
            if !row.ansi.as_deref().is_some_and(|name| !name.is_empty()) {
                return false;
            }
            if let Some(win) = window
                && (row.t_ms < win.start_ms || row.t_ms > win.end_ms)
            {
                return false;
            }
            true
        })
        .enumerate()
        .filter(|(idx, _)| idx % step == 0)
        .map(|(_, row)| row)
        .collect();

    if selected.is_empty() {
        bail!(
            "no ANSI frames selected in {}: widen or remove --window, or re-export with `sidebar play --frames --motion A..B` so motion frames retain .ansi files",
            scenario_dir.display()
        );
    }
    Ok(selected)
}

/// Read every selected `.ansi` file, validate its parsed cells with `check_grid`, and render it
/// through the shared grid-to-SVG entry.
pub(super) fn load_rendered_frames(
    scenario_dir: &Path,
    selected: Vec<IndexRow>,
    mut check_grid: impl FnMut(&Grid) -> Result<()>,
) -> Result<Vec<RenderedFrame>> {
    let index_path = scenario_dir.join("index.jsonl");
    let mut frames = Vec::with_capacity(selected.len());
    for row in selected {
        let Some(ansi_file) = row.ansi.filter(|name| !name.is_empty()) else {
            bail!(
                "selected index row at {}ms in {} has no .ansi file",
                row.t_ms,
                index_path.display()
            );
        };
        let ansi_path = scenario_dir.join(&ansi_file);
        let ansi_bytes = fs::read(&ansi_path).with_context(|| {
            format!(
                "missing or unreadable ANSI frame {} named by {}: re-export with `sidebar play --frames`",
                ansi_path.display(),
                index_path.display()
            )
        })?;
        let grid = parse_ansi(&ansi_bytes);
        check_grid(&grid)
            .with_context(|| format!("checking glyphs in ANSI frame {}", ansi_path.display()))?;
        let rendered = render_grid_to_svg(&grid)
            .with_context(|| format!("rendering ANSI frame {}", ansi_path.display()))?;
        frames.push(RenderedFrame {
            t_ms: row.t_ms,
            label: row.label,
            key: row.key,
            ansi_file,
            rendered,
        });
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn row(t_ms: u64, key: bool, label: &str, ansi: Option<&str>) -> IndexRow {
        IndexRow {
            t_ms,
            label: label.to_owned(),
            key,
            ansi: ansi.map(str::to_owned),
        }
    }

    #[test]
    fn parse_window_accepts_sidebar_play_duration_grammar() {
        let cases = [
            (
                "6s..9s",
                TimeWindow {
                    start_ms: 6_000,
                    end_ms: 9_000,
                },
            ),
            (
                "500ms..1.5s",
                TimeWindow {
                    start_ms: 500,
                    end_ms: 1_500,
                },
            ),
            (
                "0s..1m30s",
                TimeWindow {
                    start_ms: 0,
                    end_ms: 90_000,
                },
            ),
            (
                "2s..2s",
                TimeWindow {
                    start_ms: 2_000,
                    end_ms: 2_000,
                },
            ),
            (
                "0.0ms..1.001s",
                TimeWindow {
                    start_ms: 0,
                    end_ms: 1_001,
                },
            ),
            (
                "0.00005m..0.5m",
                TimeWindow {
                    start_ms: 3,
                    end_ms: 30_000,
                },
            ),
        ];
        let actual: Vec<_> = cases
            .iter()
            .map(|(raw, _)| (*raw, parse_window(raw).ok()))
            .collect();
        let expected: Vec<_> = cases.iter().map(|(raw, win)| (*raw, Some(*win))).collect();
        assert_eq!(actual, expected, "window parse mismatch");
    }

    #[test]
    fn parse_window_rejects_malformed_and_decreasing_ranges() {
        let cases = [
            ("6s", "500ms"),
            ("9s..6s", "decrease"),
            ("..9s", "500ms"),
            ("6s..", "500ms"),
            ("6x..9s", "500ms"),
            ("6s..abc", "500ms"),
            ("-1s..5s", "500ms"),
            ("1.2.3s..5s", "500ms"),
            ("0.5ms..10ms", "500ms"),
            ("0.8ms..0.2ms", "500ms"),
            ("1.0005s..2s", "500ms"),
            ("1s..1.0005s", "500ms"),
            ("0s..0.00001m", "500ms"),
        ];
        let mut unexpected = Vec::new();
        for (bad, hint) in cases {
            match parse_window(bad) {
                Ok(win) => unexpected.push(format!("`{bad}` accepted as {win:?}")),
                Err(err) => {
                    let full = format!("{err:#}");
                    if !full.contains("--window") || !full.contains(bad) || !full.contains(hint) {
                        unexpected.push(format!("`{bad}` missing expected error parts: {full}"));
                    }
                }
            }
        }
        assert!(
            unexpected.is_empty(),
            "unexpected --window parse outcomes: {unexpected:#?}"
        );
    }

    #[test]
    fn select_frames_filters_by_ansi_window_and_every() {
        let rows = vec![
            row(0, true, "open", Some("0000.ansi")),
            row(5_900, false, "before", Some("0001.ansi")),
            row(6_000, true, "start", Some("0002.ansi")),
            row(6_100, false, "step1", Some("0003.ansi")),
            row(6_200, false, "no-ansi", None),
            row(6_300, false, "step3", Some("0005.ansi")),
            row(9_000, true, "end", Some("0006.ansi")),
            row(9_100, true, "after", Some("0007.ansi")),
        ];
        let win = TimeWindow {
            start_ms: 6_000,
            end_ms: 9_000,
        };

        let all_in_window =
            select_frames(Path::new("pilot"), rows.clone(), Some(win), 1).expect("select window");
        let files: Vec<_> = all_in_window.iter().map(|r| r.ansi.as_deref()).collect();
        assert_eq!(
            files,
            vec![
                Some("0002.ansi"),
                Some("0003.ansi"),
                Some("0005.ansi"),
                Some("0006.ansi"),
            ],
            "inclusive window must keep only rows with ansi set in index order"
        );

        let every_two =
            select_frames(Path::new("pilot"), rows, Some(win), 2).expect("select every 2");
        let files: Vec<_> = every_two.iter().map(|r| r.ansi.as_deref()).collect();
        assert_eq!(
            files,
            vec![Some("0002.ansi"), Some("0005.ansi")],
            "--every 2 must keep first and every second frame after window filter"
        );

        let empty_err = select_frames(
            Path::new("pilot"),
            vec![row(1_000, false, "still", None)],
            None,
            1,
        )
        .expect_err("empty ANSI selection must fail")
        .to_string();
        assert!(
            empty_err.contains("pilot") && empty_err.contains("--motion"),
            "empty selection error must name scenario dir and --motion: {empty_err}"
        );
    }

    #[test]
    fn discover_and_read_index_handle_direct_nested_missing_and_malformed_dirs() {
        let temp = tempfile::tempdir().expect("tempdir");

        // Missing index.jsonl fails with directory path and fix.
        let empty_dir = temp.path().join("empty");
        fs::create_dir_all(&empty_dir).expect("mkdir empty");
        let err = discover_scenarios(&empty_dir)
            .expect_err("dir without index.jsonl must fail")
            .to_string();
        assert!(
            err.contains(&empty_dir.display().to_string()) && err.contains("sidebar play"),
            "missing index error must name dir and fix: {err}"
        );

        // Nested scenarios are discovered in sorted order.
        let root = temp.path().join("frames");
        let b_dir = root.join("beta");
        let a_dir = root.join("alpha");
        fs::create_dir_all(&b_dir).expect("mkdir beta");
        fs::create_dir_all(&a_dir).expect("mkdir alpha");
        fs::write(b_dir.join("index.jsonl"), "").expect("write beta index");
        fs::write(a_dir.join("index.jsonl"), "").expect("write alpha index");
        let found = discover_scenarios(&root).expect("discover nested");
        assert_eq!(found, vec![a_dir.clone(), b_dir.clone()]);
        assert_eq!(scenario_label(&root, &a_dir), "alpha");
        assert_eq!(scenario_label(&a_dir, &a_dir), "alpha");

        // Direct scenario directory is discovered directly.
        let direct = discover_scenarios(&a_dir).expect("discover direct");
        assert_eq!(direct, vec![a_dir.clone()]);

        // Malformed row names the index file, line number, and fix.
        let bad_index = a_dir.join("index.jsonl");
        fs::write(
            &bad_index,
            "{\"frame\":0,\"t_ms\":0,\"beat\":0,\"label\":\"\",\"changed\":[],\"key\":true,\"text\":\"0000.txt\",\"ansi\":\"0000.ansi\"}\n{not json}\n",
        )
        .expect("write bad index");
        let err = read_index(&a_dir)
            .expect_err("malformed row must fail")
            .to_string();
        assert!(
            err.contains(&bad_index.display().to_string()) && err.contains(":2"),
            "malformed index error must name path and line 2: {err}"
        );

        // Missing .ansi file named by a row fails with the missing path and fix.
        let missing_dir = temp.path().join("missing-ansi");
        fs::create_dir_all(&missing_dir).expect("mkdir missing-ansi");
        let missing_row = row(0, true, "open", Some("0000.ansi"));
        let selected = select_frames(&missing_dir, vec![missing_row], None, 1).expect("select");
        let err = load_rendered_frames(&missing_dir, selected, |_| Ok(()))
            .expect_err("missing .ansi file must fail")
            .to_string();
        assert!(
            err.contains("0000.ansi") && err.contains("sidebar play"),
            "missing .ansi error must name file and fix: {err}"
        );
    }
}
