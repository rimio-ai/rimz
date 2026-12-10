use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use super::{
    CACHE_DIRECTORY, cache_key, ensure_keyed, ensure_revision_with, ensure_with,
    is_rust_panic_exit_code, remove_old_indexes, scip_panic_guidance, stderr_excerpt,
};
use crate::atlas::sources::{self, Manifest, Source};

#[cfg(unix)]
fn write_fake_rust_analyzer(dir: &Path, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join("fake-rust-analyzer");
    let script = format!("#!/bin/sh\nset -eu\n{body}\n");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn commit_all(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(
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
}

fn init_git_repo(root: &Path) {
    git(root, &["init", "--quiet"]);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("Cargo.lock"), "version = 4\n").unwrap();
    fs::write(root.join("src/lib.rs"), "pub fn entry() {}\n").unwrap();
    commit_all(root, "base");
}

// The budget arms once per process; nextest runs each test in its own, so this test owns the armed
// budget for the whole process.
#[cfg(unix)]
#[test]
fn scip_overrun_removes_the_staged_file_and_returns_budget_overrun() {
    let work = tempfile::tempdir().unwrap();
    let cache_dir = work.path().join("cache");
    let staged_marker = work.path().join("staged");
    let program = write_fake_rust_analyzer(
        work.path(),
        r#"
out=""
prev=""
for arg in "$@"; do
    if [ "$prev" = "--output" ]; then
        out="$arg"
    fi
    prev="$arg"
done
printf 'partial' > "$out"
: > "$(dirname "$0")/staged"
exec sleep 120
"#,
    );
    let returned = AtomicBool::new(false);

    // The budget arms only once the fake has staged its partial index, so the overrun always cuts
    // an export that left a file behind, however slow the host is.
    let err = thread::scope(|scope| {
        scope.spawn(|| {
            while !staged_marker.exists() && !returned.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(10));
            }
            crate::deadline::arm_with("atlas", Some(Duration::from_millis(1)));
        });
        let result = ensure_keyed(
            &cache_dir,
            work.path(),
            "overrun",
            None,
            "working tree",
            &program,
            &mut SystemTime::now,
        );
        returned.store(true, Ordering::Relaxed);
        result.unwrap_err()
    });

    let overrun = err
        .downcast_ref::<crate::runner::BudgetOverrun>()
        .unwrap_or_else(|| panic!("expected BudgetOverrun, got: {err:#}"));
    assert!(
        overrun
            .summary
            .contains("xtask `atlas` exceeded its 1ms budget"),
        "{}",
        overrun.summary
    );
    assert!(
        format!("{err:#}").contains("RIMZ_XTASK_TIMEOUT="),
        "{err:#}"
    );
    assert!(staged_marker.exists(), "the fake never staged an index");
    let entries: Vec<_> = fs::read_dir(&cache_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.is_empty(),
        "staged file survived the overrun: {entries:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_failed_revision_export_removes_its_checkout() {
    let repo = tempfile::tempdir().unwrap();
    init_git_repo(repo.path());
    let target_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let program = write_fake_rust_analyzer(
        bin_dir.path(),
        r#"
if [ "${1:-}" = "--version" ]; then
    printf 'rust-analyzer 1.97.1 (test)\n'
    exit 0
fi
if [ -f "$2/src/lib.rs" ]; then
    : > "$(dirname "$0")/saw-checkout"
fi
printf 'no workspace here\n' >&2
exit 1
"#,
    );
    let sources = [Source::new("src/lib.rs", "pub fn entry() {}\n")];

    let err = ensure_revision_with(
        repo.path(),
        target_dir.path(),
        "HEAD",
        &sources,
        &program,
        &mut SystemTime::now,
    )
    .unwrap_err();

    assert!(
        format!("{err:#}").contains("rust-analyzer scip failed with"),
        "{err:#}"
    );
    assert!(
        bin_dir.path().join("saw-checkout").exists(),
        "the export never ran in a materialized checkout"
    );
    let cache_dir = target_dir.path().join(CACHE_DIRECTORY);
    let entries: Vec<_> = fs::read_dir(&cache_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.is_empty(),
        "checkout survived the failed export: {entries:?}"
    );
}

#[cfg(unix)]
#[test]
fn scip_retries_with_one_worker_on_exit_101_and_forwards_cargo_target_dir() {
    let work = tempfile::tempdir().unwrap();
    let cache_dir = work.path().join("cache");
    let custom_target = work.path().join("custom-target");
    let log_file = work.path().join("invocations.log");
    let program = write_fake_rust_analyzer(
        work.path(),
        &format!(
            r#"
if [ "${{1:-}}" = "--version" ]; then
    printf 'rust-analyzer 1.97.1 (test)\n'
    exit 0
fi
printf '%s | target=%s\n' "$*" "${{CARGO_TARGET_DIR:-}}" >> "{log}"
out=""
prev=""
single="no"
for arg in "$@"; do
    if [ "$prev" = "--output" ]; then
        out="$arg"
    fi
    if [ "$prev" = "--num-threads" ] && [ "$arg" = "1" ]; then
        single="yes"
    fi
    prev="$arg"
done
if [ "$single" = "no" ]; then
    printf 'partial' > "$out"
    printf 'thread '\''main'\'' panicked at infer.rs:1:1:\nide::inlay_hints::hints\n' >&2
    exit 101
fi
printf 'complete-index' > "$out"
"#,
            log = log_file.display()
        ),
    );

    let dest = ensure_keyed(
        &cache_dir,
        work.path(),
        "retrykey",
        Some(custom_target.clone()),
        "working tree",
        &program,
        &mut SystemTime::now,
    )
    .unwrap();

    assert_eq!(dest, cache_dir.join("index-retrykey.scip"));
    assert_eq!(fs::read_to_string(&dest).unwrap(), "complete-index");
    let log = fs::read_to_string(&log_file).unwrap();
    let lines: Vec<_> = log.lines().collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert!(!lines[0].contains("--num-threads"), "{log}");
    assert!(lines[1].contains("--num-threads 1"), "{log}");
    let expected_target = format!("target={}", custom_target.display());
    assert!(lines[0].contains(&expected_target), "{log}");
    assert!(lines[1].contains(&expected_target), "{log}");
    let entries: Vec<_> = fs::read_dir(&cache_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, ["index-retrykey.scip"]);
}

#[cfg(unix)]
#[test]
fn scip_retry_failure_cleans_staged_file_and_keeps_panic_guidance() {
    let work = tempfile::tempdir().unwrap();
    let cache_dir = work.path().join("cache");
    let program = write_fake_rust_analyzer(
        work.path(),
        r#"
if [ "${1:-}" = "--version" ]; then
    printf 'rust-analyzer 1.97.1 (test)\n'
    exit 0
fi
out=""
prev=""
for arg in "$@"; do
    if [ "$prev" = "--output" ]; then
        out="$arg"
    fi
    prev="$arg"
done
printf 'partial' > "$out"
printf 'thread '\''main'\'' panicked at infer.rs:1:1:\nide::inlay_hints::hints\n' >&2
exit 101
"#,
    );

    let err = ensure_keyed(
        &cache_dir,
        work.path(),
        "failkey",
        None,
        "working tree",
        &program,
        &mut SystemTime::now,
    )
    .unwrap_err()
    .to_string();

    assert!(err.contains("single-worker retry failed"), "{err}");
    assert!(err.contains("initial panic:"), "{err}");
    assert!(err.contains("ide::inlay_hints::hints"), "{err}");
    assert!(err.contains("closure parameter an explicit type"), "{err}");
    let entries: Vec<_> = fs::read_dir(&cache_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.is_empty(),
        "staged file survived failure: {entries:?}"
    );
}

#[test]
fn only_a_rust_panic_exit_requests_the_exact_retry() {
    assert!(is_rust_panic_exit_code(Some(101)));
    assert!(!is_rust_panic_exit_code(Some(1)));
    assert!(!is_rust_panic_exit_code(None));
}

#[test]
fn stderr_excerpt_keeps_the_panic_cause_and_backtrace_tail() {
    let stderr = b"loading\nthread 'main' panicked at crates/hir-ty/src/infer.rs:42:5:\nassertion failed: exact references\nstack backtrace:\n   0: first\n   1: second\n   2: third\n";

    assert_eq!(
        stderr_excerpt(stderr, 2),
        "thread 'main' panicked at crates/hir-ty/src/infer.rs:42:5:\nassertion failed: exact references\n...\n   1: second\n   2: third"
    );
}

#[test]
fn stderr_excerpt_does_not_repeat_a_short_panic() {
    let stderr = b"thread 'main' panicked at infer.rs:1:1:\nbroken\n";

    assert_eq!(
        stderr_excerpt(stderr, 12),
        "thread 'main' panicked at infer.rs:1:1:\nbroken"
    );
}

#[test]
fn scip_inlay_hint_panic_names_the_pass_and_closure_workaround() {
    let stderr = b"10: ide::inlay_hints::hints\n11: ide::static_index::StaticIndex::compute\n";
    let guidance = scip_panic_guidance(stderr);

    assert!(guidance.contains("ide::inlay_hints::hints"));
    assert!(guidance.contains("closure parameter an explicit type"));
    assert!(guidance.contains("upstream rust-analyzer"));
}

#[test]
fn revision_cache_key_uses_the_base_lockfile_not_the_working_tree() {
    let sources = [Source::new("src/lib.rs", "pub fn stable() {}\n")];
    let base_manifests = [
        Manifest::new("Cargo.toml", "[workspace]\nmembers = [\"crates/a\"]\n"),
        Manifest::new("crates/a/Cargo.toml", "[package]\nname = \"a\"\n"),
    ];
    let reordered_manifests = [base_manifests[1].clone(), base_manifests[0].clone()];
    let edited_manifests = [
        base_manifests[0].clone(),
        Manifest::new(
            "crates/a/Cargo.toml",
            "[package]\nname = \"a\"\n[features]\nextra = []\n",
        ),
    ];
    let version = "rust-analyzer 1.97.1 (test)";

    assert_ne!(
        cache_key(&sources, &base_manifests, b"base lockfile", version),
        cache_key(&sources, &base_manifests, b"working lockfile", version)
    );
    assert_ne!(
        cache_key(&sources, &base_manifests, b"base lockfile", version),
        cache_key(&sources, &edited_manifests, b"base lockfile", version)
    );
    assert_ne!(
        cache_key(&sources, &base_manifests, b"base lockfile", version),
        cache_key(&sources, &[], b"base lockfile", version)
    );
    assert_ne!(
        cache_key(&sources, &base_manifests, b"base lockfile", version),
        cache_key(
            &sources,
            &base_manifests,
            b"base lockfile",
            "rust-analyzer 1.98.0 (other)"
        )
    );
    assert_eq!(
        cache_key(&sources, &base_manifests, b"base lockfile", version),
        cache_key(&sources, &reordered_manifests, b"base lockfile", version)
    );
}

#[test]
fn manifests_follow_each_tree_skip_cargo_config_and_allow_minimal_roots() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet"]);
    for (relative, body) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/a\"]\n"),
        ("crates/a/Cargo.toml", "[package]\nname = \"a\"\n"),
        ("crates/a/src/lib.rs", "pub fn a() {}\n"),
        (".cargo/config.toml", "[build]\njobs = 4\n"),
        ("Cargo.lock", "version = 4\n"),
    ] {
        let path = repo.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    commit_all(repo.path(), "base");

    let target_dir = repo.path().join("target");
    let base_manifests = sources::revision_manifests(repo.path(), "HEAD").unwrap();
    let clean_manifests = sources::working_tree_manifests(repo.path(), &target_dir).unwrap();
    assert_eq!(clean_manifests, base_manifests);
    assert_eq!(
        base_manifests
            .iter()
            .map(|manifest| manifest.path.as_path())
            .collect::<Vec<_>>(),
        [Path::new("Cargo.toml"), Path::new("crates/a/Cargo.toml")]
    );

    // Editing `.cargo/config.toml` must not alter the manifest set.
    fs::write(
        repo.path().join(".cargo/config.toml"),
        "[build]\njobs = 8\n",
    )
    .unwrap();
    assert_eq!(
        sources::working_tree_manifests(repo.path(), &target_dir).unwrap(),
        base_manifests
    );

    // Editing a member manifest changes only the working tree's set, not HEAD's.
    fs::write(
        repo.path().join("crates/a/Cargo.toml"),
        "[package]\nname = \"a\"\n[features]\nf = []\n",
    )
    .unwrap();
    let edited_manifests = sources::working_tree_manifests(repo.path(), &target_dir).unwrap();
    assert_ne!(edited_manifests, base_manifests);
    assert_eq!(
        sources::revision_manifests(repo.path(), "HEAD").unwrap(),
        base_manifests
    );

    // A non-git directory with no Cargo.toml still succeeds with an empty manifest set.
    let bare = tempfile::tempdir().unwrap();
    fs::create_dir_all(bare.path().join("src")).unwrap();
    fs::write(bare.path().join("src/lib.rs"), "pub fn bare() {}\n").unwrap();
    assert!(
        sources::working_tree_manifests(bare.path(), &bare.path().join("target"))
            .unwrap()
            .is_empty()
    );
}

#[cfg(unix)]
#[test]
fn a_clean_tree_reuses_the_head_index_and_a_manifest_edit_rekeys_it() {
    let repo = tempfile::tempdir().unwrap();
    init_git_repo(repo.path());
    fs::write(
        repo.path().join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    commit_all(repo.path(), "add manifest");

    let target_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let scip_log = bin_dir.path().join("scip.log");
    let program = write_fake_rust_analyzer(
        bin_dir.path(),
        &format!(
            r#"
if [ "${{1:-}}" = "--version" ]; then
    printf 'rust-analyzer 1.97.1 (test)\n'
    exit 0
fi
printf 'scip\n' >> "{scip_log}"
out=""
prev=""
for arg in "$@"; do
    if [ "$prev" = "--output" ]; then
        out="$arg"
        break
    fi
    prev="$arg"
done
printf 'index' > "$out"
"#,
            scip_log = scip_log.display(),
        ),
    );

    let sources = [Source::new("src/lib.rs", "pub fn entry() {}\n")];
    let base_index = ensure_revision_with(
        repo.path(),
        target_dir.path(),
        "HEAD",
        &sources,
        &program,
        &mut SystemTime::now,
    )
    .unwrap();
    let clean_current_index = ensure_with(
        repo.path(),
        target_dir.path(),
        &sources,
        &program,
        &mut SystemTime::now,
    )
    .unwrap();
    assert_eq!(
        clean_current_index, base_index,
        "clean working tree must reuse the HEAD index key"
    );

    fs::write(
        repo.path().join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.0.1\"\n",
    )
    .unwrap();
    let edited_current_index = ensure_with(
        repo.path(),
        target_dir.path(),
        &sources,
        &program,
        &mut SystemTime::now,
    )
    .unwrap();
    assert_ne!(
        edited_current_index, base_index,
        "editing Cargo.toml must produce a new cache key"
    );

    let scip_calls = fs::read_to_string(&scip_log).unwrap();
    assert_eq!(
        scip_calls.lines().count(),
        2,
        "expected two SCIP exports (base + edited manifest), got:\n{scip_calls}"
    );
}

#[test]
fn eviction_keeps_the_four_newest_indexes() {
    let directory = tempfile::tempdir().unwrap();
    let epoch = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    for (name, age) in [
        ("index-1-oldest.scip", 0),
        ("index-2.scip", 1),
        ("index-3.scip", 2),
        ("index-4.scip", 3),
        ("index-5-newest.scip", 4),
    ] {
        let path = directory.path().join(name);
        fs::write(&path, name).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(epoch + Duration::from_secs(age))
            .unwrap();
    }

    remove_old_indexes(directory.path()).unwrap();

    assert!(!directory.path().join("index-1-oldest.scip").exists());
    for kept in [
        "index-2.scip",
        "index-3.scip",
        "index-4.scip",
        "index-5-newest.scip",
    ] {
        assert!(directory.path().join(kept).exists(), "missing {kept}");
    }
}

#[cfg(unix)]
#[test]
fn pass_flow_retains_base_index_across_draft_diff_inspects_and_proving_diff() {
    let repo = tempfile::tempdir().unwrap();
    init_git_repo(repo.path());
    let target_dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let scip_log = bin_dir.path().join("scip.log");
    let program = write_fake_rust_analyzer(
        bin_dir.path(),
        &format!(
            r#"
if [ "${{1:-}}" = "--version" ]; then
    printf 'rust-analyzer 1.97.1 (test)\n'
    exit 0
fi
printf 'scip\n' >> "{scip_log}"
out=""
prev=""
for arg in "$@"; do
    if [ "$prev" = "--output" ]; then
        out="$arg"
        break
    fi
    prev="$arg"
done
printf 'index' > "$out"
"#,
            scip_log = scip_log.display(),
        ),
    );

    let mut step = 0_u64;
    let epoch = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
    let mut clock = || {
        step += 1;
        epoch + Duration::from_secs(step * 10)
    };
    let exports = || fs::read_to_string(&scip_log).unwrap().lines().count();

    let base_sources = [Source::new("src/lib.rs", "pub fn entry() {}\n")];
    // 1. Draft `diff` on the clean base populates the base index once.
    let base_index = ensure_revision_with(
        repo.path(),
        target_dir.path(),
        "HEAD",
        &base_sources,
        &program,
        &mut clock,
    )
    .unwrap();
    let draft_current = ensure_with(
        repo.path(),
        target_dir.path(),
        &base_sources,
        &program,
        &mut clock,
    )
    .unwrap();
    assert_eq!(draft_current, base_index);
    assert_eq!(exports(), 1);

    // 2. Two `inspect` runs on edited working trees populate two more entries.
    let edit1_sources = [Source::new("src/lib.rs", "pub fn entry() { let _ = 1; }\n")];
    let edit1_index = ensure_with(
        repo.path(),
        target_dir.path(),
        &edit1_sources,
        &program,
        &mut clock,
    )
    .unwrap();
    let edit2_sources = [Source::new("src/lib.rs", "pub fn entry() { let _ = 2; }\n")];
    let edit2_index = ensure_with(
        repo.path(),
        target_dir.path(),
        &edit2_sources,
        &program,
        &mut clock,
    )
    .unwrap();
    assert_eq!(exports(), 3);
    assert!(
        base_index.is_file(),
        "base index must survive two inspect edits"
    );

    // 3. Proving `diff` touches the cached base index before writing current.
    let edit3_sources = [Source::new("src/lib.rs", "pub fn entry() { let _ = 3; }\n")];
    let reused_base = ensure_revision_with(
        repo.path(),
        target_dir.path(),
        "HEAD",
        &base_sources,
        &program,
        &mut clock,
    )
    .unwrap();
    assert_eq!(reused_base, base_index);
    assert_eq!(exports(), 3, "proving diff must reuse cached base index");
    let edit3_index = ensure_with(
        repo.path(),
        target_dir.path(),
        &edit3_sources,
        &program,
        &mut clock,
    )
    .unwrap();
    assert_eq!(exports(), 4);
    assert!(
        base_index.is_file(),
        "base index must stay cached after proving diff"
    );
    assert!(edit3_index.is_file());

    // 4. A follow-up proving `diff` (e.g. after a lint fix) evicts the oldest
    // inspect index while keeping the touched base index and latest current.
    let edit4_sources = [Source::new("src/lib.rs", "pub fn entry() { let _ = 4; }\n")];
    let reused_base_again = ensure_revision_with(
        repo.path(),
        target_dir.path(),
        "HEAD",
        &base_sources,
        &program,
        &mut clock,
    )
    .unwrap();
    assert_eq!(reused_base_again, base_index);
    assert_eq!(exports(), 4, "follow-up diff must still hit cached base");
    let edit4_index = ensure_with(
        repo.path(),
        target_dir.path(),
        &edit4_sources,
        &program,
        &mut clock,
    )
    .unwrap();
    assert_eq!(exports(), 5);
    assert!(
        !edit1_index.exists(),
        "oldest inspect index should be evicted"
    );
    assert!(edit2_index.is_file());
    assert!(edit3_index.is_file());
    assert!(
        base_index.is_file(),
        "touched base index must survive eviction"
    );
    assert!(edit4_index.is_file());
}
