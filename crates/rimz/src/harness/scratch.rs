//! Shared team memory-file discovery, advisory stage parsing, and checkout-board holds.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use jiff::{Timestamp, civil::DateTime, tz::TimeZone};

use super::board::BOARD_FILE;
use crate::config::DONE_STAGE;

pub(super) const PROGRESS_STAMP_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%:z";
const LEGACY_SECONDS_STAMP_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const LEGACY_MINUTES_STAMP_FORMAT: &str = "%Y-%m-%d %H:%M";
pub(super) const TEAM_LINK: &str = ".rimz/team";

/// The checkout-relative board spelling for agents and memory listings.
pub fn board_relative_path() -> String {
    format!("{TEAM_LINK}/{BOARD_FILE}")
}

/// The agent-facing board path through a checkout's archive link.
pub fn board_path(checkout: &Path) -> PathBuf {
    checkout.join(board_relative_path())
}

/// The nearest directory from `cwd` up to `root` whose team link resolves,
/// so a `--cwd` team's subdirectory reaches that team's board and memory
/// files; `root` when none does.
pub fn nearest_team_checkout(cwd: &Path, root: &Path) -> PathBuf {
    cwd.ancestors()
        .take_while(|dir| dir.starts_with(root))
        .find(|dir| board_path(dir).parent().is_some_and(Path::is_dir))
        .unwrap_or(root)
        .to_path_buf()
}

/// Resolve the archive directory even without a board, retaining an unresolved link path.
pub fn durable_board_path(checkout: &Path) -> PathBuf {
    checkout
        .join(TEAM_LINK)
        .canonicalize()
        .map(|run| run.join(BOARD_FILE))
        .unwrap_or_else(|_| board_path(checkout))
}

/// Resolve only a link to an existing dated or legacy run in this room's archive.
pub(super) fn run_dir(state: &crate::StatePaths, checkout: &Path) -> Option<PathBuf> {
    let link = checkout.join(TEAM_LINK);
    if !std::fs::symlink_metadata(&link).ok()?.is_symlink() {
        return None;
    }
    let run = link.canonicalize().ok()?;
    let archive = state.team_notes_dir.canonicalize().ok()?;
    let parent = run.parent()?;
    let is_date = |path: &Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.len() == 8 && jiff::civil::Date::strptime("%Y%m%d", name).is_ok()
            })
    };
    let in_archive = if parent == archive {
        !is_date(&run)
    } else {
        parent.parent() == Some(archive.as_path()) && is_date(parent)
    };
    (in_archive && run.is_dir()).then_some(run)
}

pub(super) fn run_team(run: &Path) -> Option<String> {
    let crate::store::notes::Kind::Team { team, .. } = crate::store::notes::Kind::read(run).ok()?;
    Some(team)
}

/// Reads an offset stamp by its own offset, and a legacy offset-less stamp in `zone`.
fn parse_progress_stamp(stamp: &str, zone: &TimeZone) -> Option<Timestamp> {
    if let Ok(at) = Timestamp::strptime(PROGRESS_STAMP_FORMAT, stamp) {
        return Some(at);
    }
    DateTime::strptime(LEGACY_SECONDS_STAMP_FORMAT, stamp)
        .or_else(|_| DateTime::strptime(LEGACY_MINUTES_STAMP_FORMAT, stamp))
        .ok()?
        .to_zoned_datetime(zone.clone())
        .ok()
        .map(|at| at.timestamp())
}

const MATCH_OPTIONS: glob::MatchOptions = glob::MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: false,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScratchFile {
    pub path: PathBuf,
    pub lines: usize,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScratchScan {
    pub files: Vec<ScratchFile>,
    pub probe_failed: bool,
}

/// Scan root-anchored patterns, returning absolute paths in sorted, deduplicated order.
pub fn scan(root: &Path, patterns: &[String]) -> ScratchScan {
    let mut scan = ScratchScan::default();
    let root = match crate::utils::env::absolute_path(root) {
        Ok(root) => root,
        Err(err) => {
            tracing::warn!(error = %err, "could not resolve team memory root");
            scan.probe_failed = true;
            return scan;
        }
    };
    for pattern in patterns {
        let pattern = pattern.strip_prefix('/').unwrap_or(pattern);
        let rooted = format!(
            "{}/{}",
            glob::Pattern::escape(&root.to_string_lossy()),
            pattern
        );
        let matches = match glob::glob_with(&rooted, MATCH_OPTIONS) {
            Ok(matches) => matches,
            Err(err) => {
                tracing::warn!(pattern, error = %err, "could not probe team memory pattern");
                scan.probe_failed = true;
                continue;
            }
        };
        for entry in matches {
            let path = match entry {
                Ok(path) => path,
                Err(err) => {
                    tracing::warn!(pattern, error = %err, "could not read team memory match");
                    scan.probe_failed = true;
                    continue;
                }
            };
            if !path.is_file() || !path.starts_with(&root) {
                continue;
            }
            let lines = std::fs::read_to_string(&path)
                .map(|text| text.lines().count())
                .unwrap_or(0);
            let modified = std::fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .ok();
            scan.files.push(ScratchFile {
                path,
                lines,
                modified,
            });
        }
    }
    scan.files.sort_by(|left, right| left.path.cmp(&right.path));
    scan.files.dedup_by(|left, right| left.path == right.path);
    scan
}

/// A staged team's memory: every Markdown file behind the archive link, which keeps `run.json` out.
pub fn memory_patterns(team: &crate::config::Team) -> Vec<String> {
    if !team.staged() {
        return Vec::new();
    }
    vec![format!("{TEAM_LINK}/*.md")]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardStage {
    pub name: String,
    pub owner: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BoardRun {
    pub stage: BoardStage,
    pub started_at: Option<Timestamp>,
    /// Start of the open visit to the board stage; absent when the ledger's open stage differs.
    pub stage_started_at: Option<Timestamp>,
    /// Whole seconds of earlier, closed visits to the board stage in this run.
    pub stage_prior_secs: u64,
    /// Every stage entered in this run, including Done.
    pub visited: BTreeSet<String>,
    pub done_at: Option<Timestamp>,
}

/// Read the current stage and run times from one blackboard snapshot.
pub(crate) fn board_run(root: &Path, zone: &TimeZone) -> Option<BoardRun> {
    let board = std::fs::read_to_string(board_path(root)).ok()?;
    parse_board_run(&board, zone)
}

pub(super) fn parse_board_run(board: &str, zone: &TimeZone) -> Option<BoardRun> {
    let mut run = BoardRun {
        stage: parse_board_stage(board)?,
        started_at: None,
        stage_started_at: None,
        stage_prior_secs: 0,
        visited: BTreeSet::new(),
        done_at: None,
    };
    let progress = parse_board_sections(board, &["Progress", "Progress log"]);
    let mut open_visit: Option<(&str, Timestamp)> = None;
    for line in progress.as_deref().unwrap_or_default().lines() {
        let Some(entry) = line.strip_prefix("- ") else {
            continue;
        };
        let entry = entry
            .split_once(" — ")
            .map_or(entry.trim_end(), |(entry, _)| entry);
        let Some((stamp, entry)) = entry.split_once(" @") else {
            continue;
        };
        let Some((by, transition)) = entry.split_once(": ") else {
            continue;
        };
        if by.is_empty() || by.contains(char::is_whitespace) {
            continue;
        }
        let (from, to) = match transition.split_once(" -> ") {
            Some((from, to)) if !from.is_empty() => (Some(from), to),
            _ => match transition.strip_prefix("opened ") {
                Some(to) => (None, to),
                None => continue,
            },
        };
        if to.is_empty() {
            continue;
        }
        let Some(at) = parse_progress_stamp(stamp, zone) else {
            continue;
        };
        // A `Done -> Done` re-flip neither restarts the run nor moves its end.
        let leaves_done = from == Some(DONE_STAGE) && to != DONE_STAGE;
        let enters_done = from != Some(DONE_STAGE) && to == DONE_STAGE;
        if run.started_at.is_none() || leaves_done {
            run.started_at = Some(at);
        }
        if enters_done && run.stage.name == DONE_STAGE {
            run.done_at = Some(at);
        }
        if from == Some(to) {
            continue;
        }
        if leaves_done {
            run.visited.clear();
            run.stage_prior_secs = 0;
            open_visit = None;
        }
        if let Some((stage, start)) = open_visit
            && stage == run.stage.name
        {
            run.stage_prior_secs += u64::try_from(at.duration_since(start).as_secs()).unwrap_or(0);
        }
        open_visit = Some((to, at));
        run.visited.insert(to.to_owned());
    }
    run.stage_started_at = open_visit
        .filter(|(stage, _)| *stage == run.stage.name)
        .map(|(_, at)| at);
    Some(run)
}

/// Read the first `Stage:` line, separating only a terminal ` (@owner)` suffix.
pub fn board_stage(root: &Path) -> Option<BoardStage> {
    let board = std::fs::read_to_string(board_path(root)).ok()?;
    parse_board_stage(&board)
}

/// Name the team holding a checkout against automatic removal, or none when free.
///
/// Done and missing boards hold nothing; stage-less or unreadable boards stay protective.
/// A symlinked `.rimz` owns no board, since registration refuses one: the board
/// behind it belongs to the checkout the link shares.
pub fn holding_team(checkout: &Path) -> Option<String> {
    if std::fs::symlink_metadata(checkout.join(".rimz")).is_ok_and(|meta| meta.is_symlink()) {
        return None;
    }
    if !board_is_open(&board_path(checkout)) {
        return None;
    }
    Some(run_team(&checkout.join(TEAM_LINK)).unwrap_or_else(|| "unknown".to_owned()))
}

pub(super) fn board_is_open(path: &Path) -> bool {
    match std::fs::read_to_string(path) {
        Ok(board) => {
            let stage = parse_board_stage(&board);
            super::fleet::team_stage_pending(stage.as_ref().map(|stage| stage.name.as_str()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}

pub(super) fn parse_board_stage(board: &str) -> Option<BoardStage> {
    let stage = board
        .lines()
        .find_map(|line| line.strip_prefix("Stage:"))?
        .trim();
    let (name, owner) = stage
        .strip_suffix(')')
        .and_then(|stage| stage.rsplit_once(" (@"))
        .filter(|(_, owner)| {
            !owner.is_empty() && !owner.contains(['(', ')']) && !owner.contains(char::is_whitespace)
        })
        .map_or((stage, None), |(name, owner)| {
            (name, Some(owner.to_owned()))
        });
    Some(BoardStage {
        name: name.to_owned(),
        owner,
    })
}

/// Read the trimmed text under `## <heading>`, up to the next ATX heading
/// outside a fenced code block; `None` when the heading is absent or the
/// section is blank.
pub fn board_section(root: &Path, heading: &str) -> Option<String> {
    let board = std::fs::read_to_string(board_path(root)).ok()?;
    parse_board_section(&board, heading)
}

fn parse_board_section(board: &str, heading: &str) -> Option<String> {
    parse_board_sections(board, &[heading])
}

fn parse_board_sections(board: &str, headings: &[&str]) -> Option<String> {
    let mut in_fence = false;
    let mut section: Option<Vec<&str>> = None;
    for line in board.lines() {
        let heading = !in_fence && is_atx_heading(line);
        if ["```", "~~~"].iter().any(|fence| line.starts_with(fence)) {
            in_fence = !in_fence;
        }
        match &mut section {
            Some(_) if heading => break,
            Some(lines) => lines.push(line),
            None if heading
                && line
                    .strip_prefix("## ")
                    .is_some_and(|title| headings.contains(&title.trim())) =>
            {
                section = Some(Vec::new());
            }
            None => {}
        }
    }
    let section = section?.join("\n");
    let section = section.trim();
    (!section.is_empty()).then(|| section.to_owned())
}

pub(super) fn is_atx_heading(line: &str) -> bool {
    let text = line.trim_start_matches('#');
    (1..=6).contains(&(line.len() - text.len()))
        && (text.is_empty() || text.starts_with([' ', '\t']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_links_accept_both_layouts_but_not_dates_deeper_paths_or_foreign_roots() {
        let temp = tempfile::tempdir().unwrap();
        let state = crate::StatePaths::under(
            crate::WorkspaceId::from_project_root(temp.path()),
            temp.path(),
        )
        .unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir_all(checkout.join(".rimz")).unwrap();
        let candidates = [
            state.team_notes_dir.join("20260101T000000Z-forge-lane"),
            state.team_notes_dir.join("20261107/002336Z-forge-lane"),
            state.team_notes_dir.join("20261107"),
            state
                .team_notes_dir
                .join("20261107/002336Z-forge-lane/deeper"),
            temp.path().join("foreign/20261107/run"),
        ];
        use std::os::unix::fs::PermissionsExt;
        let unreadable = state.team_notes_dir.join("20261108");
        std::fs::create_dir_all(&unreadable).unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o0)).unwrap();
        let mut actual = Vec::new();
        for run in &candidates {
            std::fs::create_dir_all(run).unwrap();
            let link = checkout.join(TEAM_LINK);
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(run, link).unwrap();
            actual.push(run_dir(&state, &checkout));
        }
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            actual,
            [
                Some(candidates[0].clone()),
                Some(candidates[1].clone()),
                None,
                None,
                None
            ]
        );
    }

    #[test]
    fn holding_team_follows_the_link_and_releases_done_boards() {
        let checkout = tempfile::tempdir().unwrap();
        let run = tempfile::tempdir().unwrap();
        assert_eq!(holding_team(checkout.path()), None);
        std::fs::write(checkout.path().join(BOARD_FILE), "Stage: Build\n").unwrap();
        assert_eq!(holding_team(checkout.path()), None, "legacy board ignored");
        std::fs::create_dir(checkout.path().join(".rimz")).unwrap();
        let link = checkout.path().join(TEAM_LINK);
        std::os::unix::fs::symlink(run.path(), &link).unwrap();
        std::fs::write(run.path().join("run.json"), r#"{"team":"forge"}"#).unwrap();
        assert_eq!(holding_team(checkout.path()), None, "run without a board");
        let board = run.path().join(BOARD_FILE);
        std::fs::write(&board, "Stage: Build (@coder)\nStage: Done\n").unwrap();
        assert_eq!(holding_team(checkout.path()).as_deref(), Some("forge"));
        std::fs::write(&board, "Stage: Done\nStage: Build (@coder)\n").unwrap();
        assert_eq!(holding_team(checkout.path()), None);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(run.path().join("missing"), &link).unwrap();
        assert_eq!(holding_team(checkout.path()), None, "dangling link");
    }

    #[test]
    fn holding_team_keeps_a_board_without_a_stage() {
        let checkout = tempfile::tempdir().unwrap();
        let run = checkout.path().join(TEAM_LINK);
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join(BOARD_FILE), "# Board\n## Goal\nKeep working\n").unwrap();
        std::fs::write(run.join("run.json"), r#"{"team":"forge"}"#).unwrap();
        assert_eq!(holding_team(checkout.path()).as_deref(), Some("forge"));
    }

    #[test]
    fn holding_team_names_unknown_owners() {
        let checkout = tempfile::tempdir().unwrap();
        let run = checkout.path().join(TEAM_LINK);
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join(BOARD_FILE), "Stage: Build\n").unwrap();
        assert_eq!(holding_team(checkout.path()).as_deref(), Some("unknown"));
        for owner in ["{}", "not json"] {
            std::fs::write(run.join("run.json"), owner).unwrap();
            assert_eq!(holding_team(checkout.path()).as_deref(), Some("unknown"));
        }
    }

    #[test]
    fn holding_team_keeps_unreadable_boards() {
        let checkout = tempfile::tempdir().unwrap();
        let run = checkout.path().join(TEAM_LINK);
        std::fs::create_dir_all(run.join(BOARD_FILE)).unwrap();
        assert_eq!(holding_team(checkout.path()).as_deref(), Some("unknown"));
        std::fs::write(run.join("run.json"), r#"{"team":"forge"}"#).unwrap();
        assert_eq!(holding_team(checkout.path()).as_deref(), Some("forge"));
        std::fs::remove_dir(run.join(BOARD_FILE)).unwrap();
        std::fs::write(run.join(BOARD_FILE), [0xff]).unwrap();
        assert_eq!(holding_team(checkout.path()).as_deref(), Some("forge"));
        let file_rimz = tempfile::tempdir().unwrap();
        std::fs::write(file_rimz.path().join(".rimz"), "").unwrap();
        assert_eq!(
            holding_team(file_rimz.path()).as_deref(),
            Some("unknown"),
            "a regular-file .rimz is unreadable, not a shared link"
        );
    }

    #[test]
    fn holding_team_ignores_a_board_behind_a_shared_rimz_link() {
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join(TEAM_LINK);
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join(BOARD_FILE), "Stage: Build (@coder)\n").unwrap();
        std::fs::write(run.join("run.json"), r#"{"team":"forge"}"#).unwrap();
        let worktree = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(root.path().join(".rimz"), worktree.path().join(".rimz"))
            .unwrap();
        assert_eq!(holding_team(root.path()).as_deref(), Some("forge"));
        assert_eq!(holding_team(worktree.path()), None);
    }

    #[test]
    fn board_run_reads_stage_and_optional_ledger() {
        let worktree = tempfile::tempdir().unwrap();
        assert_eq!(board_run(worktree.path(), &TimeZone::UTC), None);
        for board in [
            "# Board",
            "## Progress\n- 2026-09-12 14:02 @user: opened Plan — start",
        ] {
            assert_eq!(parse_board_run(board, &TimeZone::UTC), None);
        }
        std::fs::create_dir_all(worktree.path().join(TEAM_LINK)).unwrap();
        std::fs::write(board_path(worktree.path()), "Stage: Plan (@planner)").unwrap();
        let run = board_run(worktree.path(), &TimeZone::UTC).unwrap();
        assert_eq!(run.stage.name, "Plan");
        assert_eq!(run.stage.owner.as_deref(), Some("planner"));
        assert_eq!((run.started_at, run.done_at), (None, None));
        assert_eq!(run.stage_started_at, None);
    }

    #[test]
    fn board_run_tracks_first_start_restarts_and_last_done() {
        let zone = TimeZone::get("Asia/Kolkata").unwrap();
        let ledger = "- garbage\n- 2026-09-12 14:00 @user: nonsense — ignored\n- invalid @user: opened Plan — ignored\n- 2026-09-12 14:02 @user: opened Plan — start\n- 2026-09-12 14:03:07 @planner: Plan -> Plan — reopen\n- 2026-09-12 14:04:08 @planner: Plan -> Done — finish";
        let first = "2026-09-12T08:32:00Z".parse().unwrap();
        let finish = "2026-09-12T08:34:08Z".parse().unwrap();
        for heading in ["Progress", "Progress log"] {
            for stage in ["Plan", "Done"] {
                let board = format!(
                    "Stage: {stage}\n## {heading}\n{ledger}\n### Evidence\n- 2026-09-12 14:05 @user: Done -> Plan — outside ledger"
                );
                let run = parse_board_run(&board, &zone).unwrap();
                assert_eq!(run.started_at, Some(first));
                assert_eq!(run.done_at, (stage == "Done").then_some(finish));
                assert_eq!(run.stage_prior_secs, if stage == "Plan" { 128 } else { 0 });
                assert_eq!(run.visited, ["Plan", "Done"].map(str::to_owned).into());
                assert_eq!(run.stage_started_at, (stage == "Done").then_some(finish));
            }
        }
        let board = format!(
            "Stage: Done\n## Progress\n{ledger}\n- 2026-09-12 14:06:09 @user: Done -> Plan — restart\n- 2026-09-12 14:07:10 @planner: Plan -> Done — finish again\n- 2026-09-12 14:08:11 @planner: Done -> Done — re-flip"
        );
        let run = parse_board_run(&board, &zone).unwrap();
        assert_eq!(
            run.started_at,
            Some("2026-09-12T08:36:09Z".parse().unwrap())
        );
        assert_eq!(run.done_at, Some("2026-09-12T08:37:10Z".parse().unwrap()));
        assert_eq!(run.stage_started_at, run.done_at);
        assert_eq!(run.stage_prior_secs, 0);
        assert_eq!(run.visited, ["Plan", "Done"].map(str::to_owned).into());
        let board = "Stage: Done\n## Progress\n- 2026-09-12 14:02 @user: opened Plan\n- 2026-09-12 14:03:07 @planner: Plan -> Implement\n- 2026-09-12T16:34:08+08:00 @coder: Implement -> Done";
        let run = parse_board_run(board, &zone).unwrap();
        assert_eq!(run.started_at, Some(first));
        assert_eq!(run.done_at, Some(finish));
        let board = "Stage: Implement\n## Progress\n- 2026-09-12 14:02 @user: opened Plan\n- 2026-09-12 14:03 @planner: Plan -> Implement\n- 2026-09-12 14:04 @coder: Implement -> Review\n- 2026-09-12 14:05 @reviewer: Review -> Implement";
        let run = parse_board_run(board, &zone).unwrap();
        assert_eq!(
            run.stage_started_at,
            Some("2026-09-12T08:35:00Z".parse().unwrap())
        );
    }

    #[test]
    fn board_run_accumulates_visits_inside_the_run_window() {
        for (transitions, prior, visited, open_minute, start_minute) in [
            (vec!["opened Implement"], 0, vec!["Implement"], 0, 0),
            (
                vec![
                    "opened Plan",
                    "Plan -> Implement",
                    "Implement -> Review",
                    "Review -> Implement",
                ],
                60,
                vec!["Plan", "Implement", "Review"],
                3,
                0,
            ),
            (
                vec![
                    "opened Plan",
                    "Plan -> Implement",
                    "Implement -> Review",
                    "Review -> Submit",
                    "Submit -> Implement",
                ],
                60,
                vec!["Plan", "Implement", "Review", "Submit"],
                4,
                0,
            ),
            (
                vec![
                    "opened Plan",
                    "Plan -> Implement",
                    "Implement -> Plan",
                    "Plan -> Implement",
                ],
                60,
                vec!["Plan", "Implement"],
                3,
                0,
            ),
            (
                vec![
                    "opened Implement",
                    "Implement -> Review",
                    "Review -> Done",
                    "Done -> Plan",
                    "Plan -> Implement",
                ],
                0,
                vec!["Plan", "Implement"],
                4,
                3,
            ),
            (
                vec!["opened Implement", "Implement -> Implement"],
                0,
                vec!["Implement"],
                0,
                0,
            ),
        ] {
            let ledger = transitions
                .iter()
                .enumerate()
                .map(|(minute, transition)| {
                    format!("- 2026-09-12 14:{minute:02}:00 @user: {transition}\n")
                })
                .collect::<String>();
            let run = parse_board_run(
                &format!("Stage: Implement\n## Progress\n{ledger}"),
                &TimeZone::UTC,
            )
            .unwrap();
            let stamp = |minute| {
                format!("2026-09-12T14:{minute:02}:00Z")
                    .parse::<Timestamp>()
                    .unwrap()
            };
            assert_eq!(
                run.visited,
                visited.into_iter().map(str::to_owned).collect(),
                "{ledger}"
            );
            assert_eq!(run.stage_prior_secs, prior, "{ledger}");
            assert_eq!(run.stage_started_at, Some(stamp(open_minute)), "{ledger}");
            assert_eq!(run.started_at, Some(stamp(start_minute)), "{ledger}");
            let now = stamp(10);
            assert!(
                prior
                    + u64::try_from(now.duration_since(run.stage_started_at.unwrap()).as_secs())
                        .unwrap()
                    <= u64::try_from(now.duration_since(run.started_at.unwrap()).as_secs())
                        .unwrap()
            );
        }
    }

    #[test]
    fn board_run_negative_visit_contributes_zero() {
        let run = parse_board_run("Stage: Plan\n## Progress\n- 2026-09-12 14:02 @user: opened Plan\n- 2026-09-12 14:01 @user: Plan -> Review\n- 2026-09-12 14:03 @user: Review -> Plan", &TimeZone::UTC).unwrap();
        assert_eq!(run.visited, ["Plan", "Review"].map(str::to_owned).into());
        assert_eq!(run.stage_prior_secs, 0);
    }

    #[test]
    fn board_run_does_not_parse_transitions_in_notes() {
        let board = "Stage: Done\n## Progress\n- 2026-09-12 14:02:03 @user: Plan -> Plan — later -> Done\n- 2026-09-12 14:04:05 @user: opened Plan — Done -> Plan";
        let run = parse_board_run(board, &TimeZone::UTC).unwrap();
        assert_eq!(
            run.started_at,
            Some("2026-09-12T14:02:03Z".parse().unwrap())
        );
        assert_eq!(run.done_at, None);
        assert_eq!(run.stage_started_at, None);
    }

    #[test]
    fn scan_preserves_rooted_matching_deduplication_and_probe_failures() {
        let worktree = tempfile::tempdir().expect("worktree");
        let root = worktree.path().join("root[1]");
        std::fs::create_dir(&root).expect("root with glob syntax");
        std::fs::write(root.join("blackboard.md"), "one\ntwo\n").expect("board");
        std::fs::write(root.join("plan-notes.md"), "one\n").expect("plan");
        std::fs::write(root.join("review-notes.md"), [0xff]).expect("unreadable text");
        std::fs::write(root.join(".hidden-notes.md"), "hidden").expect("hidden notes");
        std::fs::create_dir(root.join("state")).expect("state directory");
        std::fs::write(root.join("state/nested-notes.md"), "nested").expect("nested notes");
        let patterns = [
            "/blackboard.md",
            "missing.md",
            "/*-notes.md",
            "state/",
            "plan-notes.md",
        ]
        .map(str::to_owned);
        let result = scan(&root, &patterns);
        assert!(!result.probe_failed);
        assert_eq!(
            result
                .files
                .iter()
                .map(|file| (file.path.clone(), file.lines))
                .collect::<Vec<_>>(),
            [
                (root.join(".hidden-notes.md"), 1),
                (root.join("blackboard.md"), 2),
                (root.join("plan-notes.md"), 1),
                (root.join("review-notes.md"), 0),
            ]
        );
        assert!(
            result
                .files
                .iter()
                .all(|file| file.path.is_absolute() && file.modified.is_some())
        );
        let mut invalid_patterns = patterns.to_vec();
        invalid_patterns.push("[abc.md".to_owned());
        let failed = scan(&root, &invalid_patterns);
        assert!(failed.probe_failed);
        assert_eq!(failed.files, result.files);
        assert!(scan(&root, &[]).files.is_empty());
    }

    #[test]
    fn team_memory_follows_the_archive_link_not_extra_excludes() {
        let checkout = tempfile::tempdir().unwrap();
        let archive = tempfile::tempdir().unwrap();
        std::fs::create_dir(checkout.path().join(".rimz")).unwrap();
        std::os::unix::fs::symlink(archive.path(), checkout.path().join(".rimz/team")).unwrap();
        std::fs::write(archive.path().join("blackboard.md"), "Stage: Plan\n").unwrap();
        std::fs::write(archive.path().join("plan-notes.md"), "notes\n").unwrap();
        std::fs::write(archive.path().join("draft.md"), "draft\n").unwrap();
        std::fs::write(archive.path().join("run.json"), "{}").unwrap();
        std::fs::write(checkout.path().join("extra.tmp"), "extra").unwrap();
        let team: crate::config::Team =
            toml::from_str("stages = ['Plan']\nscratch-files = ['/extra.tmp']").unwrap();
        let patterns = memory_patterns(&team);
        assert_eq!(patterns, [".rimz/team/*.md"]);
        let scan = scan(checkout.path(), &patterns);
        assert!(!scan.probe_failed);
        assert_eq!(
            scan.files
                .iter()
                .map(|file| file
                    .path
                    .strip_prefix(checkout.path())
                    .unwrap()
                    .to_str()
                    .unwrap())
                .collect::<Vec<_>>(),
            [
                ".rimz/team/blackboard.md",
                ".rimz/team/draft.md",
                ".rimz/team/plan-notes.md"
            ]
        );
        assert_eq!(board_stage(checkout.path()).unwrap().name, "Plan");
        let plain: crate::config::Team = toml::from_str("scratch-files = ['/extra.tmp']").unwrap();
        assert!(memory_patterns(&plain).is_empty());
    }

    #[test]
    fn board_stage_keeps_compound_names_and_optional_owner() {
        let worktree = tempfile::tempdir().expect("worktree");
        std::fs::create_dir_all(worktree.path().join(TEAM_LINK)).unwrap();
        let board = board_path(worktree.path());
        assert_eq!(board_stage(worktree.path()), None);
        for (text, name, owner) in [
            (
                "# Board\nStage: Implement (delta) (@coder)\nStage: Review (@reviewer)",
                "Implement (delta)",
                Some("coder"),
            ),
            ("Stage: Implement (delta)", "Implement (delta)", None),
            ("Stage: Plan (@planner) more", "Plan (@planner) more", None),
            ("Stage: Plan (@planner)\r\n", "Plan", Some("planner")),
            (
                " Stage: ignored\nStage: Review  changes",
                "Review  changes",
                None,
            ),
        ] {
            std::fs::write(&board, text).expect("board");
            assert_eq!(
                board_stage(worktree.path()),
                Some(BoardStage {
                    name: name.to_owned(),
                    owner: owner.map(str::to_owned),
                })
            );
        }
        std::fs::write(&board, "# No stage").expect("board without stage");
        assert_eq!(board_stage(worktree.path()), None);
        std::fs::write(&board, [0xff]).expect("unreadable text");
        assert_eq!(board_stage(worktree.path()), None);
    }

    #[test]
    fn board_section_reads_to_the_next_heading_and_drops_blank_sections() {
        let worktree = tempfile::tempdir().expect("worktree");
        assert_eq!(board_section(worktree.path(), "Result"), None);
        let text = "# Blackboard\r\nStage: Done\r\n\r\n## Results\r\nwrong\r\n## Result\r\n\r\nPR: https://x/1\r\n#412 merged\r\n```sh\r\n# rerun the gate\r\n## not a heading\r\n```\r\n- tests pass\r\n\r\n### Detail\r\nnot included\r\n## Empty\r\n  \r\n## Tail\r\nlast";
        for (heading, section) in [
            (
                "Result",
                Some(
                    "PR: https://x/1\n#412 merged\n```sh\n# rerun the gate\n## not a heading\n```\n- tests pass",
                ),
            ),
            ("Results", Some("wrong")),
            ("Empty", None),
            ("Tail", Some("last")),
            ("Missing", None),
            ("Detail", None),
        ] {
            assert_eq!(
                parse_board_section(text, heading).as_deref(),
                section,
                "{heading}"
            );
        }
        assert_eq!(
            parse_board_section(
                "## Goal\n~~~md\n## Result\nquoted\n~~~\n\n## Result\n- real\n",
                "Result"
            )
            .as_deref(),
            Some("- real")
        );
        std::fs::create_dir_all(worktree.path().join(TEAM_LINK)).unwrap();
        std::fs::write(board_path(worktree.path()), text).expect("board");
        assert_eq!(
            board_section(worktree.path(), "Tail").as_deref(),
            Some("last")
        );
    }

    #[cfg(unix)]
    #[test]
    fn nearest_team_checkout_takes_the_nearest_link_below_the_root() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("checkout");
        let sub = root.join("app");
        let deep = sub.join("src");
        let run = temp.path().join("run");
        std::fs::create_dir_all(&deep).expect("create checkout dirs");
        std::fs::create_dir_all(&run).expect("create run dir");
        std::fs::create_dir_all(sub.join(".rimz")).expect("create link parent");

        assert_eq!(nearest_team_checkout(&deep, &root), root);

        std::os::unix::fs::symlink(&run, sub.join(".rimz/team")).expect("link run");
        assert_eq!(nearest_team_checkout(&deep, &root), sub);
        assert_eq!(nearest_team_checkout(&root, &root), root);

        std::fs::remove_dir(&run).expect("drop run dir");
        assert_eq!(
            nearest_team_checkout(&deep, &root),
            root,
            "a dangling link is no team board"
        );
    }
}
