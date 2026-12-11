//! Volatile Environment facts sampled as a prompt is submitted: the team's memory-file listing, an
//! optional board-missing note, and git state.
//!
//! The launch reminder carries the facts that hold for the whole process. A listing or a branch
//! sampled at launch is stale before the agent reads it, so a launch stamped with
//! [`ENV_RUNTIME_ENV`](super::launch::ENV_RUNTIME_ENV) gets them here instead, as one reminder
//! block returned through the provider's prompt-submit hook reply. Everything on this path is
//! enrichment: a failed probe drops its part and never fails the hook.
//!
//! The hook frontend builds the block for the first prompt of each conversation in each provider
//! process without waiting on the drainer, checking [`Claim::check`] before sampling and calling
//! [`Claim::spend`] immediately before emitting the reply, attaching only when the spend wins.
//! After appending a `SessionStart` frame, the frontend pre-filters via the adapter's pure
//! side-conversation predicate and, on a decoded side conversation, spends that session's claim so
//! its prompt stays silent. The drainer calls [`sample`] only on prompts carrying a delivered
//! stage notice, and never touches the claim marker.
//!
//! The git fence is sampled at the hook's resolved worktree root; the memory-file listing and
//! board-missing paragraph scan the nearest ancestor from the hook process's own working directory
//! up to that worktree root whose `.rimz/team` link resolves, else the worktree root (via
//! [`scratch::nearest_team_checkout`]). The payload's `cwd` decides neither. The board-missing
//! paragraph also requires the scanned `.rimz/team` directory to exist. Git probes share one
//! one-second deadline (`GIT_DEADLINE`). The cap bounds the git fence; the listing and
//! board-missing paragraph are uncapped and count together against `BLOCK_CAP`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::board::BOARD_FILE;
use super::launch_context::{self, escape_reminder_text};
use super::{launch_reminders, scratch, team_stage};
use crate::disk::paths::RuntimePaths;
use crate::workspace::ResolvedWorkspace;

/// Both git commands together.
const GIT_DEADLINE: Duration = Duration::from_secs(1);
/// Below Claude's 10,000-character context cap and Codex's roughly 2,500-token spill.
const BLOCK_CAP: usize = 4_000;
/// A sampled git line longer than this is cut, so five commit subjects cannot spend the cap.
const LINE_CAP: usize = 200;
const HEADING: &str = "### Environment\n\nSampled as this prompt was submitted.\n\n";
const LEADER_NO_BOARD: &str = "There is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.";
const MEMBER_NO_BOARD: &str = "There is no board yet; the leader has not opened it.";
const CLAIM_DIR: &str = "runtime-env";
const GIT_STATUS: &[&str] = &["--no-optional-locks", "status", "--short", "--branch"];
const GIT_LOG: &[&str] = &["--no-optional-locks", "log", "-5", "--oneline"];

/// An unspent once-marker for one conversation in one provider process.
///
/// Check before sampling with [`Self::check`] and call [`Self::spend`] immediately before
/// emitting the reply, so a hook killed while sampling leaves the next prompt to try again.
#[must_use]
pub struct Claim {
    marker: PathBuf,
}

impl Claim {
    /// Returns an unspent claim when no marker exists yet for `(kind, pid, session)`.
    /// When the marker already exists, refreshes its mtime so `rimz gc` keeps it alive
    /// while the conversation continues prompting.
    pub fn check(
        runtime: &RuntimePaths,
        kind: &str,
        session: &str,
        pid: Option<u32>,
    ) -> Option<Self> {
        let start = pid.and_then(crate::proc::process_start_token);
        Self::check_for_process(
            runtime,
            kind,
            session,
            pid.map(|pid| (pid, start.as_deref())),
        )
    }

    fn check_for_process(
        runtime: &RuntimePaths,
        kind: &str,
        session: &str,
        process: Option<(u32, Option<&str>)>,
    ) -> Option<Self> {
        let process = process.map_or_else(String::new, |(pid, start)| {
            format!("{pid}:{}", start.unwrap_or_default())
        });
        let marker = runtime
            .live_path(CLAIM_DIR)
            .join(crate::store::sidecar::digest(
                kind,
                &format!("{process}\0{session}"),
            ));
        match std::fs::File::open(&marker) {
            Ok(file) => {
                // gc reaps the marker by age, so a conversation still prompting keeps it fresh.
                let _ = file.set_modified(std::time::SystemTime::now());
                None
            }
            Err(_) => Some(Self { marker }),
        }
    }

    /// Record the marker on disk, returning whether this feed won the claim.
    ///
    /// Returns `false` when another overlapping feed already created the marker
    /// (`AlreadyExists`). A marker that cannot be written logs a warning and counts
    /// as a win, leaving future prompts free to fire again rather than dropping the block.
    #[must_use]
    pub fn spend(self) -> bool {
        if let Some(parent) = self.marker.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            tracing::warn!(
                %error,
                path = %self.marker.display(),
                "runtime environment: claim not recorded"
            );
            return true;
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.marker)
        {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(error) => {
                tracing::warn!(
                    %error,
                    path = %self.marker.display(),
                    "runtime environment: claim not recorded"
                );
                true
            }
        }
    }
}

/// Sample and render the prompt-time Environment block.
///
/// The git fence samples at `workspace.worktree_root`; the memory-file listing and
/// board-missing paragraph scan [`scratch::nearest_team_checkout`] from `hook_cwd`
/// up to `workspace.worktree_root`.
pub fn sample<'a>(
    workspace: &ResolvedWorkspace,
    hook_cwd: &Path,
    team: Option<&str>,
    role: Option<&str>,
    member_profiles: impl IntoIterator<Item = Option<&'a str>>,
) -> Option<String> {
    let team = team.and_then(|name| {
        team_stage::load_member_team(workspace, name, member_profiles)
            .map(|loaded| loaded.team)
            .inspect_err(|error| {
                tracing::warn!(%error, "runtime environment: team listing unavailable");
            })
            .ok()
    });
    let patterns = team
        .as_ref()
        .map(scratch::memory_patterns)
        .unwrap_or_default();
    let is_leader = team
        .as_ref()
        .is_some_and(|team| role.is_some() && team.leader.as_deref() == role);
    let team_checkout = if hook_cwd.starts_with(&workspace.worktree_root) {
        scratch::nearest_team_checkout(hook_cwd, &workspace.worktree_root)
    } else {
        let canonical = hook_cwd
            .canonicalize()
            .unwrap_or_else(|_| crate::utils::path::normalize_path_lexical(hook_cwd));
        scratch::nearest_team_checkout(&canonical, &workspace.worktree_root)
    };
    render(
        &workspace.worktree_root,
        &team_checkout,
        &patterns,
        is_leader,
    )
}

fn render(
    worktree: &Path,
    team_checkout: &Path,
    patterns: &[String],
    is_leader: bool,
) -> Option<String> {
    let scratch = scratch::scan(team_checkout, patterns);
    let listing = launch_context::files_listing(patterns, team_checkout, &scratch);
    let team_dir_exists = scratch::board_path(team_checkout)
        .parent()
        .is_some_and(Path::is_dir);
    let no_board = (listing.is_some()
        && team_dir_exists
        && !scratch.probe_failed
        && !scratch
            .files
            .iter()
            .any(|file| file.path.file_name() == Some(OsStr::new(BOARD_FILE))))
    .then_some(if is_leader {
        LEADER_NO_BOARD
    } else {
        MEMBER_NO_BOARD
    });
    let mut head_parts = Vec::with_capacity(2);
    if let Some(listing) = listing.as_deref() {
        head_parts.push(listing);
    }
    if let Some(note) = no_board {
        head_parts.push(note);
    }
    let frame =
        |parts: &[&str]| launch_reminders::wrap(&format!("{HEADING}{}", parts.join("\n\n")));
    let without_git = (!head_parts.is_empty()).then(|| frame(&head_parts));
    let reserved = without_git
        .as_ref()
        .map_or_else(|| frame(&[""]).len(), |block| block.len() + 2);
    let Some(git) = git_block(worktree, BLOCK_CAP.saturating_sub(reserved + 1)) else {
        return without_git;
    };
    head_parts.push(&git);
    Some(frame(&head_parts))
}

/// Both commands, or nothing: a branch line without its log reads as a repository with no history.
fn git_block(worktree: &Path, budget: usize) -> Option<String> {
    let started = Instant::now();
    let run = |args: &[&str]| {
        let left = GIT_DEADLINE.checked_sub(started.elapsed())?;
        let output = crate::proc::run_bounded_git_output(worktree, args, left).ok()?;
        (output.status.success() && !output.timed_out)
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let status = run(GIT_STATUS)?;
    let log = run(GIT_LOG)?;
    Some(git_fence(&status, &log, budget))
}

/// The git fence, with status lines past `budget` characters collapsed into a count. Only the lines
/// that can fit are sampled, so a huge status costs the budget and not its length.
fn git_fence(status: &str, log: &str, budget: usize) -> String {
    const STATUS_HEAD: &str = "```\n$ git status --short --branch\n";
    const LOG_HEAD: &str = "$ git log -5 --oneline\n";
    const FOOT: &str = "```";
    let log: String = log.lines().map(|line| sampled_line(line) + "\n").collect();
    let total = status.lines().count();
    let collapsed = |kept: usize| match total - kept {
        0 => String::new(),
        more => format!("({more} more lines)\n"),
    };
    let mut kept = Vec::new();
    let mut used = STATUS_HEAD.len() + LOG_HEAD.len() + log.len() + FOOT.len();
    for line in status.lines().map(sampled_line) {
        if used + line.len() + 1 > budget {
            break;
        }
        used += line.len() + 1;
        kept.push(line);
    }
    while used + collapsed(kept.len()).len() > budget
        && let Some(line) = kept.pop()
    {
        used -= line.len() + 1;
    }
    let mut text = String::with_capacity(used + collapsed(kept.len()).len());
    text.push_str(STATUS_HEAD);
    for line in &kept {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(&collapsed(kept.len()));
    text.push_str(LOG_HEAD);
    text.push_str(&log);
    text.push_str(FOOT);
    text
}

/// One git line, escaped and then capped: escaping grows `&`, `<`, and `>`, so a cap on the raw
/// text would not bound what the block spends.
fn sampled_line(line: &str) -> String {
    let escaped = escape_reminder_text(line);
    if escaped.chars().count() <= LINE_CAP {
        return escaped;
    }
    let mut kept = String::new();
    let mut length = 0;
    for ch in line.chars() {
        let piece = escape_reminder_text(ch.encode_utf8(&mut [0; 4]));
        length += piece.chars().count();
        if length >= LINE_CAP {
            break;
        }
        kept.push_str(&piece);
    }
    kept + "…"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime(root: &Path) -> RuntimePaths {
        RuntimePaths::under(crate::ids::WorkspaceId::from_project_root(root), root).unwrap()
    }

    fn repo(subject: &str) -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(repo.path())
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.path().join("lib.rs"), "fn a() {}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", subject]);
        repo
    }

    #[test]
    fn claim_fires_once_per_process_and_session() {
        let dir = tempfile::tempdir().unwrap();
        let rt = runtime(dir.path());
        let first = Claim::check_for_process(&rt, "claude", "sess-1", Some((41, Some("100"))))
            .expect("first prompt is unspent");
        assert!(
            !rt.live_path(CLAIM_DIR).exists(),
            "checking the claim never writes the marker before spend"
        );
        let racing = Claim::check_for_process(&rt, "claude", "sess-1", Some((41, Some("100"))))
            .expect("an unspent check leaves an overlapping feed to try again");
        assert!(first.spend(), "the first spend creates the marker and wins");
        assert!(
            !racing.spend(),
            "an overlapping spend after AlreadyExists loses the race"
        );
        assert!(
            Claim::check_for_process(&rt, "claude", "sess-1", Some((41, Some("100")))).is_none()
        );
        let marker = std::fs::read_dir(rt.live_path(CLAIM_DIR))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let modified = || std::fs::metadata(&marker).unwrap().modified().unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(7200);
        std::fs::File::open(&marker)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(
            Claim::check_for_process(&rt, "claude", "sess-1", Some((41, Some("100")))).is_none()
        );
        assert!(
            modified() > old,
            "a spent claim still prompting stays out of gc"
        );
        assert!(
            Claim::check_for_process(&rt, "claude", "sess-2", Some((41, Some("100")))).is_some(),
            "new session id in same process"
        );
        assert!(
            Claim::check_for_process(&rt, "claude", "sess-1", Some((42, Some("100")))).is_some(),
            "same session id in new pid"
        );
        assert!(
            Claim::check_for_process(&rt, "claude", "sess-1", Some((41, Some("101")))).is_some(),
            "same session id with new start token"
        );
        assert!(
            Claim::check_for_process(&rt, "codex", "sess-1", Some((41, Some("100")))).is_some()
        );
        let none_owner = Claim::check_for_process(&rt, "claude", "sess-1", None).expect("no owner");
        assert!(none_owner.spend());
        assert!(Claim::check_for_process(&rt, "claude", "sess-1", None).is_none());

        // A marker that cannot be written counts as a win and fires again.
        let blocked_dir = tempfile::tempdir().unwrap();
        let blocked_rt = runtime(blocked_dir.path());
        std::fs::create_dir_all(blocked_rt.live_path(CLAIM_DIR).parent().unwrap()).unwrap();
        std::fs::write(blocked_rt.live_path(CLAIM_DIR), b"not a dir").unwrap();
        let unwritable = Claim::check_for_process(&blocked_rt, "claude", "sess-1", None)
            .expect("unwritable marker dir still allows attempt");
        assert!(
            unwritable.spend(),
            "an unwritable marker counts as a win so the prompt still gets its block"
        );
        assert!(
            Claim::check_for_process(&blocked_rt, "claude", "sess-1", None).is_some(),
            "a marker that could not be written fires again"
        );
    }

    #[test]
    fn block_lists_memory_files_then_git_state() {
        let repo = repo("init");
        std::fs::create_dir_all(repo.path().join(".rimz/team")).unwrap();
        for name in ["blackboard.md", "explore-notes.md", "run.json"] {
            std::fs::write(repo.path().join(".rimz/team").join(name), "notes\n").unwrap();
        }
        let patterns = [".rimz/team/*.md".to_owned()];
        let block = render(repo.path(), repo.path(), &patterns, true).unwrap();
        let (head, log) = block.split_once("$ git log -5 --oneline\n").unwrap();
        assert_eq!(
            head,
            "<system_reminder>\n### Environment\n\nSampled as this prompt was submitted.\n\n```\n$ ls .rimz/team/*.md\nblackboard.md  explore-notes.md\n```\n\n```\n$ git status --short --branch\n## main\n?? .rimz/\n"
        );
        let (commit, tail) = log.split_once('\n').unwrap();
        assert!(commit.ends_with(" init"), "{commit}");
        assert_eq!(tail, "```\n</system_reminder>");
        assert_eq!(
            render(repo.path(), repo.path(), &[], true)
                .unwrap()
                .matches("```")
                .count(),
            2,
            "no listing outside a team"
        );
    }

    #[test]
    fn a_directory_outside_git_yields_no_git_fence() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(render(dir.path(), dir.path(), &[], true), None);
        // Without a `.rimz/team` directory, the listing shows no files and adds no paragraph.
        assert_eq!(
            render(dir.path(), dir.path(), &["blackboard.md".to_owned()], true).unwrap(),
            "<system_reminder>\n### Environment\n\nSampled as this prompt was submitted.\n\n```\n$ ls blackboard.md\n(no such files)\n```\n</system_reminder>"
        );
        // Once `.rimz/team` exists without `blackboard.md`, the paragraph appears with no git
        // fence.
        std::fs::create_dir_all(dir.path().join(".rimz/team")).unwrap();
        assert_eq!(
            render(dir.path(), dir.path(), &["blackboard.md".to_owned()], true).unwrap(),
            "<system_reminder>\n### Environment\n\nSampled as this prompt was submitted.\n\n```\n$ ls blackboard.md\n(no such files)\n```\n\nThere is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.\n</system_reminder>"
        );
        assert_eq!(
            render(dir.path(), dir.path(), &["blackboard.md".to_owned()], false).unwrap(),
            "<system_reminder>\n### Environment\n\nSampled as this prompt was submitted.\n\n```\n$ ls blackboard.md\n(no such files)\n```\n\nThere is no board yet; the leader has not opened it.\n</system_reminder>"
        );
    }

    #[test]
    fn board_missing_paragraph_follows_scan_certainty_and_role() {
        let repo = repo("init");
        let patterns = [".rimz/team/*.md".to_owned()];

        // Absent `.rimz/team` directory -> no board-missing paragraph.
        let absent_dir = render(repo.path(), repo.path(), &patterns, true).unwrap();
        assert!(
            absent_dir.contains("```\n$ ls .rimz/team/*.md\n(no such files)\n```"),
            "{absent_dir}"
        );
        assert!(
            !absent_dir.contains("There is no board yet"),
            "{absent_dir}"
        );

        std::fs::create_dir_all(repo.path().join(".rimz/team")).unwrap();
        std::fs::write(repo.path().join(".rimz/team/plan-notes.md"), "plan\n").unwrap();

        let leader = render(repo.path(), repo.path(), &patterns, true).unwrap();
        assert!(
            leader.contains(
                "```\n$ ls .rimz/team/*.md\nplan-notes.md\n```\n\nThere is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.\n\n```\n$ git status --short --branch\n"
            ),
            "{leader}"
        );

        let member = render(repo.path(), repo.path(), &patterns, false).unwrap();
        assert!(
            member.contains(
                "```\n$ ls .rimz/team/*.md\nplan-notes.md\n```\n\nThere is no board yet; the leader has not opened it.\n\n```\n$ git status --short --branch\n"
            ),
            "{member}"
        );

        // No listing -> no paragraph.
        let no_listing = render(repo.path(), repo.path(), &[], true).unwrap();
        assert!(
            !no_listing.contains("There is no board yet"),
            "{no_listing}"
        );

        // Failed probe -> no paragraph even when blackboard.md is absent.
        let invalid = [".rimz/team/*.md".to_owned(), "[bad".to_owned()];
        let failed_probe = render(repo.path(), repo.path(), &invalid, true).unwrap();
        assert!(
            failed_probe.contains("RimZ could not inspect every pattern."),
            "{failed_probe}"
        );
        assert!(
            !failed_probe.contains("There is no board yet"),
            "{failed_probe}"
        );

        // Paragraph counts with the listing against BLOCK_CAP, shrinking the git fence.
        for index in 0..200 {
            std::fs::write(
                repo.path().join(format!("dirty-file-{index:03}.txt")),
                "changed\n",
            )
            .unwrap();
        }
        let capped_leader = render(repo.path(), repo.path(), &patterns, true).unwrap();
        let capped_member = render(repo.path(), repo.path(), &patterns, false).unwrap();
        assert!(
            capped_leader.len() <= BLOCK_CAP,
            "paragraph must count against BLOCK_CAP: {} > {BLOCK_CAP}",
            capped_leader.len()
        );
        assert!(
            capped_leader.contains("There is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage."),
            "{capped_leader}"
        );
        assert!(capped_leader.contains(" more lines)\n"), "{capped_leader}");
        assert!(
            capped_leader.matches("?? dirty-file-").count()
                < capped_member.matches("?? dirty-file-").count(),
            "longer leader paragraph must leave fewer status lines than member paragraph"
        );

        // Board present -> no paragraph.
        std::fs::write(repo.path().join(".rimz/team/blackboard.md"), "# Board\n").unwrap();
        let with_board = render(repo.path(), repo.path(), &patterns, true).unwrap();
        assert!(
            !with_board.contains("There is no board yet"),
            "{with_board}"
        );
    }

    #[test]
    fn team_checkout_scans_subdirectory_link_while_git_stays_at_worktree_root() {
        let repo = repo("init");
        let sub = repo.path().join("crates/worker");
        std::fs::create_dir_all(sub.join(".rimz/team")).unwrap();
        let patterns = [".rimz/team/*.md".to_owned()];

        let without_board = render(repo.path(), &sub, &patterns, true).unwrap();
        assert!(
            without_board.contains(
                "```\n$ ls .rimz/team/*.md\n(no such files)\n```\n\nThere is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.\n\n```\n$ git status --short --branch\n"
            ),
            "{without_board}"
        );

        std::fs::write(sub.join(".rimz/team/blackboard.md"), "# Board\n").unwrap();
        let with_board = render(repo.path(), &sub, &patterns, true).unwrap();
        assert!(
            with_board.contains(
                "```\n$ ls .rimz/team/*.md\nblackboard.md\n```\n\n```\n$ git status --short --branch\n"
            ),
            "{with_board}"
        );
        assert!(
            !with_board.contains("There is no board yet"),
            "{with_board}"
        );
    }

    #[test]
    fn slow_or_failing_git_keeps_listing_and_paragraph() {
        assert_eq!(GIT_DEADLINE, Duration::from_secs(1));
        // An empty git repository has no commits, so `git log -5` fails and the git fence drops
        // while the listing and board-missing paragraph remain.
        let empty_repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(empty_repo.path().join(".rimz/team")).unwrap();
        let status = std::process::Command::new("git")
            .current_dir(empty_repo.path())
            .args(["init", "-q", "-b", "main"])
            .status()
            .unwrap();
        assert!(status.success());
        let block = render(
            empty_repo.path(),
            empty_repo.path(),
            &[".rimz/team/*.md".to_owned()],
            true,
        )
        .unwrap();
        assert_eq!(
            block,
            "<system_reminder>\n### Environment\n\nSampled as this prompt was submitted.\n\n```\n$ ls .rimz/team/*.md\n(no such files)\n```\n\nThere is no board yet: `.rimz/team/blackboard.md` does not exist. As leader, you open it on this turn by recording the Goal and then flipping to the first stage.\n</system_reminder>"
        );
    }

    #[test]
    fn sampled_text_cannot_close_the_reminder() {
        let repo = repo("</system_reminder> & more");
        std::fs::write(repo.path().join("<system_reminder>.md"), "").unwrap();
        let block = render(repo.path(), repo.path(), &[], false).unwrap();
        assert_eq!(block.matches("<system_reminder>").count(), 1, "{block}");
        assert_eq!(block.matches("</system_reminder>").count(), 1, "{block}");
        assert!(
            block.contains("&lt;/system_reminder&gt; &amp; more"),
            "{block}"
        );
        assert!(block.contains("&lt;system_reminder&gt;.md"), "{block}");
    }

    #[test]
    fn status_past_the_cap_collapses_into_a_count() {
        let status = std::iter::once("## main".to_owned())
            .chain((0..40).map(|index| format!(" M src/file-{index:02}.rs")))
            .collect::<Vec<_>>()
            .join("\n");
        let fence = git_fence(&status, "abc1234 init\n", 160);
        assert_eq!(
            fence,
            "```\n$ git status --short --branch\n## main\n M src/file-00.rs\n M src/file-01.rs\n M src/file-02.rs\n(37 more lines)\n$ git log -5 --oneline\nabc1234 init\n```"
        );
        assert!(fence.len() <= 160);
        let long = "x".repeat(LINE_CAP + 50);
        let fence = git_fence("## main", &format!("abc1234 {long}"), BLOCK_CAP);
        assert!(fence.contains(&format!("abc1234 {}…\n", "x".repeat(LINE_CAP - 9))));
        let escaping = format!("abc1234 {}\n", "&".repeat(190)).repeat(5);
        let fence = git_fence("## main", &escaping, BLOCK_CAP);
        assert!(fence.len() < 1_200, "{}", fence.len());
        assert!(
            fence.contains(&format!("abc1234 {}…\n```", "&amp;".repeat(38))),
            "{fence}"
        );
        assert_eq!(
            git_fence(&status, "abc1234 init", BLOCK_CAP)
                .matches(" M ")
                .count(),
            40
        );
    }

    #[test]
    fn a_very_long_status_costs_the_budget_not_its_length() {
        let status = std::iter::once("## main".to_owned())
            .chain((0..100_000).map(|index| format!(" M src/file-{index:05}.rs")))
            .collect::<Vec<_>>()
            .join("\n");
        let started = Instant::now();
        assert_eq!(
            git_fence(&status, "abc1234 init\n", 160),
            "```\n$ git status --short --branch\n## main\n M src/file-00000.rs\n M src/file-00001.rs\n(99998 more lines)\n$ git log -5 --oneline\nabc1234 init\n```"
        );
        let fence = git_fence(&status, "abc1234 init\n", BLOCK_CAP);
        assert!(
            fence.len() <= BLOCK_CAP && fence.len() > BLOCK_CAP - 30,
            "{}",
            fence.len()
        );
        assert!(fence.contains(" more lines)\n$ git log -5 --oneline\nabc1234 init\n```"));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
    }
}
