use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::{files, runner};

use super::sources::{self, Manifest, Source};

const CACHE_DIRECTORY: &str = "atlas";
const CACHE_PREFIX: &str = "index-";
const CACHE_SUFFIX: &str = ".scip";
const KEY_LENGTH: usize = 16;
const RETAINED_INDEXES: usize = 4;
const RUST_PANIC_EXIT_CODE: i32 = 101;

/// Returns the SCIP index for the exact working-tree snapshot in `sources`.
///
/// The cache key covers every discovered Rust source, workspace `Cargo.toml`
/// manifests, `Cargo.lock`, and the `rust-analyzer --version` string because
/// rust-analyzer's workspace model and SCIP output depend on all four.
pub(super) fn ensure(root: &Path, sources: &[Source]) -> Result<PathBuf> {
    let target_dir = files::target_dir(root);
    ensure_with(
        root,
        &target_dir,
        sources,
        "rust-analyzer",
        &mut SystemTime::now,
    )
}

fn ensure_with(
    root: &Path,
    target_dir: &Path,
    sources: &[Source],
    program: &str,
    now: &mut dyn FnMut() -> SystemTime,
) -> Result<PathBuf> {
    let cache_dir = target_dir.join(CACHE_DIRECTORY);
    let lockfile = root.join("Cargo.lock");
    let lockfile_bytes = fs::read(&lockfile)
        .with_context(|| format!("reading {} for atlas index key", lockfile.display()))?;
    let manifests = sources::working_tree_manifests(root, target_dir)?;
    let version = rust_analyzer_version(program, root)?;
    let key = cache_key(sources, &manifests, &lockfile_bytes, &version);
    ensure_keyed(&cache_dir, root, &key, None, "working tree", program, now)
}

pub(super) fn ensure_revision(root: &Path, revision: &str, sources: &[Source]) -> Result<PathBuf> {
    let target_dir = files::target_dir(root);
    ensure_revision_with(
        root,
        &target_dir,
        revision,
        sources,
        "rust-analyzer",
        &mut SystemTime::now,
    )
}

fn ensure_revision_with(
    root: &Path,
    target_dir: &Path,
    revision: &str,
    sources: &[Source],
    program: &str,
    now: &mut dyn FnMut() -> SystemTime,
) -> Result<PathBuf> {
    let cache_dir = target_dir.join(CACHE_DIRECTORY);
    let lockfile = sources::revision_blob(root, revision, Path::new("Cargo.lock"))?;
    let manifests = sources::revision_manifests(root, revision)?;
    let version = rust_analyzer_version(program, root)?;
    let key = cache_key(sources, &manifests, &lockfile, &version);
    let destination = cache_path(&cache_dir, &key);
    if destination.is_file() {
        return reuse_cached(&cache_dir, destination, &key, now);
    }

    fs::create_dir_all(&cache_dir)
        .with_context(|| format!("creating atlas index cache {}", cache_dir.display()))?;
    let checkout = cache_dir.join(format!("checkout-{key}-{}", process::id()));
    if checkout.exists() {
        fs::remove_dir_all(&checkout)
            .with_context(|| format!("removing stale Atlas checkout {}", checkout.display()))?;
    }
    fs::create_dir(&checkout)
        .with_context(|| format!("creating Atlas checkout {}", checkout.display()))?;
    let result = materialize_revision(root, revision, &checkout).and_then(|()| {
        ensure_keyed(
            &cache_dir,
            &checkout,
            &key,
            Some(target_dir.to_path_buf()),
            revision,
            program,
            now,
        )
    });
    let cleanup = fs::remove_dir_all(&checkout)
        .with_context(|| format!("removing Atlas checkout {}", checkout.display()));
    match (result, cleanup) {
        (Ok(path), Ok(())) => Ok(path),
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(cleanup)) => Err(error.context(format!(
            "Atlas indexing also failed to clean up its checkout: {cleanup:#}"
        ))),
        (Ok(_), Err(error)) => Err(error),
    }
}

fn cache_path(cache_dir: &Path, key: &str) -> PathBuf {
    cache_dir.join(format!("{CACHE_PREFIX}{key}{CACHE_SUFFIX}"))
}

#[expect(
    clippy::print_stderr,
    reason = "atlas says when it reads a cached SCIP index instead of a fresh export"
)]
fn reuse_cached(
    cache_dir: &Path,
    destination: PathBuf,
    key: &str,
    now: &mut dyn FnMut() -> SystemTime,
) -> Result<PathBuf> {
    touch(&destination, now())?;
    remove_old_indexes(cache_dir)?;
    eprintln!("atlas: reusing cached SCIP index {key}");
    Ok(destination)
}

fn touch(path: &Path, modified: SystemTime) -> Result<()> {
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(modified))
        .with_context(|| format!("touching Atlas index {}", path.display()))
}

fn materialize_revision(root: &Path, revision: &str, checkout: &Path) -> Result<()> {
    let mut archive = Command::new("git")
        .args(["archive", revision])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("archiving Atlas base `{revision}`"))?;
    let archive_stdout = archive
        .stdout
        .take()
        .context("opening git archive stdout")?;
    let mut archive_stderr = archive
        .stderr
        .take()
        .context("opening git archive stderr")?;
    let stderr_reader = std::thread::spawn(move || {
        let mut stderr = Vec::new();
        archive_stderr.read_to_end(&mut stderr).map(|_| stderr)
    });
    let output = Command::new("tar")
        .args(["-x", "-C"])
        .arg(checkout)
        .stdin(archive_stdout)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("extracting Atlas base archive")?;
    let archive_status = archive.wait().context("waiting for git archive")?;
    let archive_stderr = stderr_reader
        .join()
        .map_err(|_| anyhow::anyhow!("git archive stderr reader panicked"))?
        .context("reading git archive stderr")?;
    if !archive_status.success() {
        bail!(
            "git archive `{revision}` failed: {}",
            String::from_utf8_lossy(&archive_stderr).trim()
        );
    }
    if !output.status.success() {
        bail!(
            "extracting git archive `{revision}` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[expect(
    clippy::print_stderr,
    reason = "atlas reports the start of an expensive SCIP regeneration"
)]
fn ensure_keyed(
    cache_dir: &Path,
    index_root: &Path,
    key: &str,
    cargo_target_dir: Option<PathBuf>,
    label: &str,
    program: &str,
    now: &mut dyn FnMut() -> SystemTime,
) -> Result<PathBuf> {
    let destination = cache_path(cache_dir, key);
    if destination.is_file() {
        return reuse_cached(cache_dir, destination, key, now);
    }

    fs::create_dir_all(cache_dir)
        .with_context(|| format!("creating atlas index cache {}", cache_dir.display()))?;

    let staged = cache_dir.join(format!(
        ".{CACHE_PREFIX}{key}{CACHE_SUFFIX}.tmp.{}",
        process::id()
    ));
    files::remove_stale_file(&staged)?;

    eprintln!(
        "atlas: generating rust-analyzer SCIP index for {label} (key {key}; this can take over a minute, then caches under {})",
        cache_dir.display()
    );
    let output = run_scip(
        program,
        index_root,
        &staged,
        None,
        cargo_target_dir.as_deref(),
    );
    let mut output = match output {
        Ok(output) => output,
        Err(error) => {
            let _ = files::remove_stale_file(&staged);
            if error.is::<runner::BudgetOverrun>() {
                return Err(error);
            }
            return Err(error).context("running rust-analyzer scip");
        }
    };
    let initial_panic = if rust_analyzer_panicked(&output) {
        let excerpt = stderr_excerpt(output.stderr.as_bytes(), 12);
        let guidance = scip_panic_guidance(output.stderr.as_bytes());
        files::remove_stale_file(&staged)?;
        eprintln!(
            "atlas: rust-analyzer panicked; retrying the exact SCIP export with one cache-priming worker"
        );
        output = match run_scip(
            program,
            index_root,
            &staged,
            Some(1),
            cargo_target_dir.as_deref(),
        ) {
            Ok(output) => output,
            Err(error) => {
                let _ = files::remove_stale_file(&staged);
                if error.is::<runner::BudgetOverrun>() {
                    return Err(error);
                }
                return Err(error).context(format!(
                    "retrying rust-analyzer scip after an internal panic:\n{excerpt}\n\n{guidance}"
                ));
            }
        };
        Some((excerpt, guidance))
    } else {
        None
    };
    if !output.status.success() {
        let _ = files::remove_stale_file(&staged);
        let stderr = stderr_excerpt(output.stderr.as_bytes(), 12);
        if let Some((initial_panic, guidance)) = initial_panic {
            bail!(
                "rust-analyzer scip panicked, then its single-worker retry failed with {}:\n{stderr}\n\ninitial panic:\n{initial_panic}\n\n{guidance}",
                output.status
            );
        }
        if stderr.is_empty() {
            bail!("rust-analyzer scip failed with {}", output.status);
        }
        bail!(
            "rust-analyzer scip failed with {}:\n{stderr}",
            output.status
        );
    }
    if !staged.is_file() {
        bail!(
            "rust-analyzer scip succeeded without writing {}",
            staged.display()
        );
    }

    // Another atlas process may have populated the same content-addressed
    // destination while rust-analyzer was running. Its output is equivalent.
    if destination.is_file() {
        files::remove_stale_file(&staged)?;
    } else {
        fs::rename(&staged, &destination)
            .with_context(|| format!("installing atlas SCIP index {}", destination.display()))?;
    }
    touch(&destination, now())?;
    remove_old_indexes(cache_dir)?;
    Ok(destination)
}

fn run_scip(
    program: &str,
    root: &Path,
    destination: &Path,
    num_threads: Option<usize>,
    cargo_target_dir: Option<&Path>,
) -> Result<runner::Captured> {
    let mut args = vec![
        OsString::from("scip"),
        root.as_os_str().to_os_string(),
        OsString::from("--output"),
        destination.as_os_str().to_os_string(),
    ];
    if let Some(num_threads) = num_threads {
        args.push(OsString::from("--num-threads"));
        args.push(OsString::from(num_threads.to_string()));
    }
    let mut envs = Vec::new();
    if let Some(cargo_target_dir) = cargo_target_dir {
        envs.push(("CARGO_TARGET_DIR", cargo_target_dir.to_path_buf()));
    }
    runner::run_streamed(root, program, &args, &envs, &[], &mut |_| {})
}

fn rust_analyzer_panicked(output: &runner::Captured) -> bool {
    is_rust_panic_exit_code(output.status.code())
}

fn is_rust_panic_exit_code(code: Option<i32>) -> bool {
    code == Some(RUST_PANIC_EXIT_CODE)
}

fn scip_panic_guidance(stderr: &[u8]) -> &'static str {
    if String::from_utf8_lossy(stderr).contains("ide::inlay_hints::hints") {
        "failing rust-analyzer pass: ide::inlay_hints::hints during SCIP static-index export\n\
         This is an upstream rust-analyzer closure-inference bug. Work around it by giving the \
         offending closure parameter an explicit type or replacing the closure with a named function, \
         then rerun Atlas."
    } else {
        "failing rust-analyzer pass: SCIP static-index export\n\
         This is an internal rust-analyzer failure. Try rewriting the expression named by the panic \
         with more explicit types, then rerun Atlas."
    }
}

fn cache_key(
    sources: &[Source],
    manifests: &[Manifest],
    lockfile_bytes: &[u8],
    rust_analyzer_version: &str,
) -> String {
    let mut ordered_sources = sources.iter().collect::<Vec<_>>();
    ordered_sources.sort_by(|left, right| left.path.cmp(&right.path));

    let mut ordered_manifests = manifests.iter().collect::<Vec<_>>();
    ordered_manifests.sort_by(|left, right| left.path.cmp(&right.path));

    let mut hasher = Sha256::new();
    hasher.update((ordered_sources.len() as u64).to_le_bytes());
    for source in ordered_sources {
        hash_field(&mut hasher, source.path.as_os_str().as_encoded_bytes());
        hash_field(&mut hasher, source.text.as_bytes());
    }
    hasher.update((ordered_manifests.len() as u64).to_le_bytes());
    for manifest in ordered_manifests {
        hash_field(&mut hasher, manifest.path.as_os_str().as_encoded_bytes());
        hash_field(&mut hasher, &manifest.bytes);
    }
    hash_field(&mut hasher, lockfile_bytes);
    hash_field(&mut hasher, rust_analyzer_version.as_bytes());

    let digest = hex::encode(hasher.finalize());
    digest[..KEY_LENGTH].to_owned()
}

fn hash_field(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// Queries `rust-analyzer --version` once per `(program, root)` in this process
/// so both base-revision and working-tree keys share one version probe and
/// installation check.
fn rust_analyzer_version(program: &str, root: &Path) -> Result<String> {
    static CACHE: OnceLock<Mutex<BTreeMap<(String, PathBuf), String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    let key = (program.to_owned(), root.to_path_buf());
    if let Some(version) = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(version);
    }
    let version = check_rust_analyzer(program, root)?;
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, version.clone());
    Ok(version)
}

fn check_rust_analyzer(program: &str, root: &Path) -> Result<String> {
    let output = match Command::new(program)
        .arg("--version")
        .current_dir(root)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!(rust_analyzer_install_message())
        }
        Err(error) => return Err(error).context("checking rust-analyzer --version"),
    };
    if !output.status.success() {
        bail!(
            "rust-analyzer --version failed with {}\n\n{}",
            output.status,
            rust_analyzer_install_message()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn rust_analyzer_install_message() -> &'static str {
    "rust-analyzer is required to build the Atlas reference index\n\nInstall it with:\n  rustup component add rust-analyzer\n\nor install rust-analyzer on PATH"
}

fn stderr_excerpt(stderr: &[u8], lines: usize) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let mut tail = stderr.lines().rev().take(lines).collect::<Vec<_>>();
    tail.reverse();
    let tail = tail.join("\n");

    let mut panic = stderr
        .lines()
        .skip_while(|line| !line.contains(" panicked at "))
        .take_while(|line| !line.starts_with("stack backtrace:"))
        .take(8)
        .collect::<Vec<_>>();
    while panic.last().is_some_and(|line| line.trim().is_empty()) {
        panic.pop();
    }
    let panic = panic.join("\n");
    if panic.is_empty() || tail.contains(&panic) {
        tail
    } else if tail.is_empty() {
        panic
    } else {
        format!("{panic}\n...\n{tail}")
    }
}

fn remove_old_indexes(cache_dir: &Path) -> Result<()> {
    let mut indexes = Vec::new();
    for entry in fs::read_dir(cache_dir)
        .with_context(|| format!("reading atlas index cache {}", cache_dir.display()))?
    {
        let entry = entry.with_context(|| format!("reading entry in {}", cache_dir.display()))?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let is_index = {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(CACHE_PREFIX) && name.ends_with(CACHE_SUFFIX)
        };
        if !is_index {
            continue;
        }
        indexes.push((entry.metadata()?.modified()?, entry.path()));
    }
    indexes.sort_by(|left, right| right.cmp(left));
    for (_, path) in indexes.into_iter().skip(RETAINED_INDEXES) {
        fs::remove_file(&path)
            .with_context(|| format!("removing stale Atlas index {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "index/tests.rs"]
mod tests;
