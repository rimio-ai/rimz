use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use syn::Meta;
use syn::punctuated::Punctuated;
use syn::token::Comma;

use crate::source_files;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Manifest {
    pub(super) path: PathBuf,
    pub(super) bytes: Vec<u8>,
}

impl Manifest {
    #[cfg(test)]
    pub(super) fn new(path: impl Into<PathBuf>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            bytes: bytes.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Source {
    pub(super) path: PathBuf,
    #[serde(skip)]
    pub(super) text: String,
    #[serde(skip)]
    kind: SourceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum SourceKind {
    Production,
    Test,
    TestSupport,
}

impl Source {
    #[cfg(test)]
    pub(super) fn new(path: impl Into<PathBuf>, text: impl Into<String>) -> Self {
        let path = path.into();
        Self {
            kind: if source_files::is_test_file(&path) {
                SourceKind::Test
            } else {
                SourceKind::Production
            },
            path,
            text: text.into(),
        }
    }

    pub(super) fn is_production(&self) -> bool {
        self.kind == SourceKind::Production
    }

    pub(super) fn is_test(&self) -> bool {
        self.kind == SourceKind::Test
    }
}

pub(super) fn revision_sources(root: &Path, revision: &str) -> Result<Vec<Source>> {
    let paths = revision_regular_paths(root, revision)?
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
        .collect::<Vec<_>>();
    let blobs = read_revision_blobs(root, revision, &paths)?;
    let mut sources = Vec::with_capacity(blobs.len());
    for (path, bytes) in blobs {
        let text = String::from_utf8(bytes)
            .with_context(|| format!("{} at `{revision}` is not UTF-8", path.display()))?;
        sources.push(Source {
            path,
            text,
            kind: SourceKind::Production,
        });
    }
    classify_sources(&mut sources);
    Ok(sources)
}

pub(super) fn revision_manifests(root: &Path, revision: &str) -> Result<Vec<Manifest>> {
    let paths = revision_regular_paths(root, revision)?
        .into_iter()
        .filter(|path| path.file_name() == Some(OsStr::new("Cargo.toml")))
        .collect::<Vec<_>>();
    let blobs = read_revision_blobs(root, revision, &paths)?;
    Ok(blobs
        .into_iter()
        .map(|(path, bytes)| Manifest { path, bytes })
        .collect())
}

fn has_dot_dir(path: &Path) -> bool {
    path.parent().is_some_and(|parent| {
        parent.components().any(|component| {
            matches!(
                component,
                Component::Normal(name) if name.as_encoded_bytes().starts_with(b".")
            )
        })
    })
}

/// The revision's files as the working-tree walk would see them: regular files
/// only (no symlinks or submodules), outside dot-directories.
fn revision_regular_paths(root: &Path, revision: &str) -> Result<Vec<PathBuf>> {
    let output = Command::new("git")
        .args(["ls-tree", "-r", "-z", revision, "--"])
        .current_dir(root)
        .output()
        .with_context(|| format!("listing files at `{revision}`"))?;
    if !output.status.success() {
        bail!(
            "git ls-tree `{revision}` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut paths = Vec::new();
    for entry in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        // One non-UTF-8 name must not fail every revision load; atlas skips such a file.
        let Ok(entry) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some((meta, path)) = entry.split_once('\t') else {
            bail!("git ls-tree returned a malformed record");
        };
        let path = PathBuf::from(path);
        if meta.starts_with("100") && !has_dot_dir(&path) {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn read_revision_blobs(
    root: &Path,
    revision: &str,
    paths: &[PathBuf],
) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut child = Command::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("starting git cat-file --batch")?;
    let mut stdin = child.stdin.take().context("opening git cat-file stdin")?;
    let requests = paths
        .iter()
        .map(|path| format!("{revision}:{}\n", path.display()))
        .collect::<String>();
    let writer = std::thread::spawn(move || stdin.write_all(requests.as_bytes()));
    let mut stdout = BufReader::new(child.stdout.take().context("opening git cat-file stdout")?);
    let mut blobs = Vec::with_capacity(paths.len());
    for path in paths {
        let mut header = String::new();
        stdout
            .read_line(&mut header)
            .context("reading git cat-file header")?;
        let fields = header.split_whitespace().collect::<Vec<_>>();
        if fields.last() == Some(&"missing") {
            bail!("git object `{revision}:{}` is missing", path.display());
        }
        let size = fields
            .get(2)
            .context("malformed git cat-file header")?
            .parse::<usize>()
            .context("invalid git cat-file object size")?;
        let mut bytes = vec![0; size];
        stdout
            .read_exact(&mut bytes)
            .context("reading git cat-file object")?;
        let mut newline = [0];
        stdout
            .read_exact(&mut newline)
            .context("reading git cat-file separator")?;
        blobs.push((path.clone(), bytes));
    }
    let status = child.wait().context("waiting for git cat-file")?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("git cat-file request writer panicked"))?
        .context("writing git cat-file requests")?;
    if !status.success() {
        bail!("git cat-file --batch failed");
    }
    Ok(blobs)
}

pub(super) fn changed_paths(root: &Path, base: &str) -> Result<BTreeSet<PathBuf>> {
    let diff = Command::new("git")
        .args(["diff", "--no-renames", "--name-only", "-z", base, "--"])
        .current_dir(root)
        .output()
        .with_context(|| format!("listing paths changed from `{base}`"))?;
    if !diff.status.success() {
        bail!(
            "git diff from `{base}` failed: {}",
            String::from_utf8_lossy(&diff.stderr).trim()
        );
    }
    let status = Command::new("git")
        .args(["status", "--porcelain", "-z", "--untracked-files=all"])
        .current_dir(root)
        .output()
        .context("listing working-tree changes")?;
    if !status.status.success() {
        bail!(
            "git status failed: {}",
            String::from_utf8_lossy(&status.stderr).trim()
        );
    }

    let mut paths = nul_paths(&diff.stdout)?;
    let records = status.stdout.split(|byte| *byte == 0).collect::<Vec<_>>();
    let mut index = 0;
    while let Some(record) = records.get(index).filter(|record| !record.is_empty()) {
        if record.len() < 4 || record[2] != b' ' {
            bail!("git status returned a malformed porcelain record");
        }
        let code = &record[..2];
        paths.insert(PathBuf::from(
            std::str::from_utf8(&record[3..]).context("git status returned a non-UTF-8 path")?,
        ));
        if code.contains(&b'R') || code.contains(&b'C') {
            index += 1;
            let original = records
                .get(index)
                .filter(|record| !record.is_empty())
                .context("git status omitted a renamed path")?;
            paths.insert(PathBuf::from(
                std::str::from_utf8(original)
                    .context("git status returned a non-UTF-8 renamed path")?,
            ));
        }
        index += 1;
    }
    Ok(paths)
}

fn nul_paths(output: &[u8]) -> Result<BTreeSet<PathBuf>> {
    output
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| {
            std::str::from_utf8(path)
                .map(PathBuf::from)
                .context("git returned a non-UTF-8 path")
        })
        .collect()
}

pub(super) fn revision_blob(root: &Path, revision: &str, path: &Path) -> Result<Vec<u8>> {
    let object = format!("{revision}:{}", path.display());
    let output = Command::new("git")
        .args(["cat-file", "blob", &object])
        .current_dir(root)
        .output()
        .with_context(|| format!("reading `{object}`"))?;
    if !output.status.success() {
        bail!(
            "git cat-file `{object}` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

pub(super) fn working_tree_manifests(root: &Path, target_dir: &Path) -> Result<Vec<Manifest>> {
    let skipped = skipped_target_dirs(root, target_dir);
    let mut manifests = Vec::new();
    walk(root, root, &skipped, &mut |relative, path| {
        if path.file_name() == Some(OsStr::new("Cargo.toml")) {
            let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
            manifests.push(Manifest {
                path: relative,
                bytes,
            });
        }
        Ok(())
    })?;
    Ok(manifests)
}

pub(super) fn working_tree_rust_sources(root: &Path) -> Result<Vec<Source>> {
    working_tree_rust_sources_under(root, root)
}

/// The working tree's Rust sources under `directory`, paths kept relative to
/// `root`. Module classification sees only these files, so `directory` holds
/// whole crates' module trees.
pub(super) fn working_tree_rust_sources_under(
    root: &Path,
    directory: &Path,
) -> Result<Vec<Source>> {
    working_tree_rust_sources_under_with_target(root, directory, &crate::files::target_dir(root))
}

fn working_tree_rust_sources_under_with_target(
    root: &Path,
    directory: &Path,
    target_dir: &Path,
) -> Result<Vec<Source>> {
    let skipped = skipped_target_dirs(root, target_dir);
    let mut sources = Vec::new();
    walk(root, directory, &skipped, &mut |relative, path| {
        if path.extension().is_some_and(|extension| extension == "rs") {
            let text =
                fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            sources.push(Source {
                path: relative,
                text,
                kind: SourceKind::Production,
            });
        }
        Ok(())
    })?;
    classify_sources(&mut sources);
    Ok(sources)
}

/// Keeps literal `root/target` beside `CARGO_TARGET_DIR`: when the configured
/// target directory moves elsewhere, a stale `root/target` can still hold
/// materialized `atlas/checkout-*` trees and generated `out/*.rs` files.
fn skipped_target_dirs(root: &Path, configured_target: &Path) -> Vec<PathBuf> {
    let mut skipped = vec![root.join("target")];
    if !skipped.iter().any(|path| path == configured_target) {
        skipped.push(configured_target.to_path_buf());
    }
    if let (Ok(canon_root), Ok(canon_target)) =
        (fs::canonicalize(root), fs::canonicalize(configured_target))
        && let Ok(relative) = canon_target.strip_prefix(&canon_root)
        && !relative.as_os_str().is_empty()
    {
        let rooted = root.join(relative);
        if !skipped.iter().any(|path| path == &rooted) {
            skipped.push(rooted);
        }
    }
    skipped
}

fn walk(
    root: &Path,
    directory: &Path,
    skipped_dirs: &[PathBuf],
    on_file: &mut dyn FnMut(PathBuf, &Path) -> Result<()>,
) -> Result<()> {
    let mut entries = fs::read_dir(directory)
        .with_context(|| format!("reading {}", directory.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .with_context(|| format!("reading file type of {}", path.display()))?;
        if file_type.is_dir() {
            if entry.file_name().as_encoded_bytes().starts_with(b".")
                || skipped_dirs.iter().any(|skipped| skipped == &path)
            {
                continue;
            }
            walk(root, &path, skipped_dirs, on_file)?;
        } else if file_type.is_file() {
            let relative = path
                .strip_prefix(root)
                .with_context(|| format!("making {} root-relative", path.display()))?
                .to_path_buf();
            on_file(relative, &path)?;
        }
    }
    Ok(())
}

fn classify_sources(sources: &mut [Source]) {
    for source in sources.iter_mut() {
        if source_files::is_test_file(&source.path) {
            source.kind = SourceKind::Test;
        }
    }

    let indexes = sources
        .iter()
        .enumerate()
        .map(|(index, source)| (source.path.clone(), index))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut modules = Vec::new();
    for (parent, source) in sources.iter().enumerate() {
        let Ok(file) = syn::parse_file(&source.text) else {
            continue;
        };
        for module in file.items.iter().filter_map(|item| match item {
            syn::Item::Mod(module) if module.content.is_none() => Some(module),
            _ => None,
        }) {
            let declared_kind = cfg_source_kind(&module.attrs);
            for candidate in module_file_candidates(&source.path, &module.ident.to_string()) {
                if let Some(child) = indexes.get(&candidate) {
                    modules.push((parent, *child, declared_kind));
                    break;
                }
            }
        }
    }

    loop {
        let mut changed = false;
        for &(parent, child, declared_kind) in &modules {
            let inherited = match sources[parent].kind {
                SourceKind::Production => declared_kind,
                kind => Some(kind),
            };
            let Some(kind) = inherited else {
                continue;
            };
            let merged = merge_source_kind(sources[child].kind, kind);
            if merged != sources[child].kind {
                sources[child].kind = merged;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

fn module_file_candidates(parent: &Path, module: &str) -> [PathBuf; 2] {
    let directory = match parent.file_name().and_then(std::ffi::OsStr::to_str) {
        Some("lib.rs" | "main.rs" | "mod.rs") => parent.parent().unwrap_or_else(|| Path::new("")),
        _ => {
            let mut directory = parent.to_path_buf();
            directory.set_extension("");
            return [
                directory.join(format!("{module}.rs")),
                directory.join(module).join("mod.rs"),
            ];
        }
    };
    [
        directory.join(format!("{module}.rs")),
        directory.join(module).join("mod.rs"),
    ]
}

fn merge_source_kind(current: SourceKind, declared: SourceKind) -> SourceKind {
    match (current, declared) {
        (SourceKind::Test, _) | (_, SourceKind::Test) => SourceKind::Test,
        (SourceKind::TestSupport, _) | (_, SourceKind::TestSupport) => SourceKind::TestSupport,
        _ => SourceKind::Production,
    }
}

/// Classifies the one cfg rule used throughout Atlas: `test` is test code,
/// `feature = "testkit"` is test-support code, `all`/`any` merge with test
/// winning, and every other predicate is production code.
pub(super) fn cfg_source_kind(attributes: &[syn::Attribute]) -> Option<SourceKind> {
    attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg"))
        .filter_map(|attribute| attribute.parse_args::<Meta>().ok())
        .filter_map(|predicate| cfg_predicate_kind(&predicate))
        .reduce(merge_source_kind)
}

fn cfg_predicate_kind(predicate: &Meta) -> Option<SourceKind> {
    match predicate {
        Meta::Path(path) if path.is_ident("test") => Some(SourceKind::Test),
        Meta::NameValue(value) if value.path.is_ident("feature") => match &value.value {
            syn::Expr::Lit(value) => match &value.lit {
                syn::Lit::Str(feature) if feature.value() == "testkit" => {
                    Some(SourceKind::TestSupport)
                }
                _ => None,
            },
            _ => None,
        },
        Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(Punctuated::<Meta, Comma>::parse_terminated)
            .ok()?
            .iter()
            .filter_map(cfg_predicate_kind)
            .reduce(merge_source_kind),
        Meta::List(list) if list.path.is_ident("any") => {
            let predicates = list
                .parse_args_with(Punctuated::<Meta, Comma>::parse_terminated)
                .ok()?;
            let kinds = predicates
                .iter()
                .map(cfg_predicate_kind)
                .collect::<Option<Vec<_>>>()?;
            kinds.into_iter().reduce(merge_source_kind)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn working_tree_sources_come_back_sorted_by_path() {
        let root = tempfile::tempdir().unwrap();
        let names = ["m", "c", "q", "a", "k", "e", "o", "g", "b", "i", "d", "n"];
        for directory in ["src/z", "src"] {
            fs::create_dir_all(root.path().join(directory)).unwrap();
            for name in names {
                fs::write(root.path().join(format!("{directory}/{name}.rs")), "").unwrap();
            }
        }
        let paths = working_tree_rust_sources(root.path())
            .unwrap()
            .into_iter()
            .map(|source| source.path)
            .collect::<Vec<_>>();
        let mut sorted = paths.clone();
        sorted.sort();

        assert_eq!(paths.len(), 2 * names.len());
        assert_eq!(paths, sorted);
    }

    #[test]
    fn changed_paths_include_untracked_files() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init"]);
        git(root.path(), &["config", "user.email", "atlas@example.test"]);
        git(root.path(), &["config", "user.name", "Atlas Test"]);
        fs::write(root.path().join("tracked.txt"), "base\n").unwrap();
        git(root.path(), &["add", "tracked.txt"]);
        git(root.path(), &["commit", "-m", "base"]);
        fs::write(root.path().join("tracked.txt"), "changed\n").unwrap();
        fs::write(root.path().join("untracked.md"), "new\n").unwrap();

        let paths = changed_paths(root.path(), "HEAD").unwrap();

        assert_eq!(
            paths,
            BTreeSet::from([PathBuf::from("tracked.txt"), PathBuf::from("untracked.md")])
        );
    }

    #[test]
    fn changed_paths_include_both_sides_of_committed_rename() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init"]);
        git(root.path(), &["config", "user.email", "atlas@example.test"]);
        git(root.path(), &["config", "user.name", "Atlas Test"]);
        fs::write(root.path().join("outside.rs"), "pub struct Moved;\n").unwrap();
        git(root.path(), &["add", "outside.rs"]);
        git(root.path(), &["commit", "-m", "base"]);
        fs::create_dir(root.path().join("selected")).unwrap();
        fs::rename(
            root.path().join("outside.rs"),
            root.path().join("selected/inside.rs"),
        )
        .unwrap();
        git(root.path(), &["add", "--all"]);
        git(root.path(), &["commit", "-m", "move into selected path"]);

        let paths = changed_paths(root.path(), "HEAD^").unwrap();

        assert_eq!(
            paths,
            BTreeSet::from([
                PathBuf::from("outside.rs"),
                PathBuf::from("selected/inside.rs"),
            ])
        );
    }

    #[cfg(unix)]
    #[test]
    fn revision_sources_skip_a_non_utf8_file_name() {
        use std::os::unix::ffi::OsStrExt;

        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init"]);
        git(root.path(), &["config", "user.email", "atlas@example.test"]);
        git(root.path(), &["config", "user.name", "Atlas Test"]);
        fs::write(root.path().join("lib.rs"), "pub fn entry() {}\n").unwrap();
        git(root.path(), &["add", "lib.rs"]);
        // Staged straight into the index, so no filesystem has to accept the name.
        let blob = Command::new("git")
            .args(["rev-parse", ":lib.rs"])
            .current_dir(root.path())
            .output()
            .unwrap();
        let mut cacheinfo = b"100644,".to_vec();
        cacheinfo.extend_from_slice(blob.stdout.trim_ascii());
        cacheinfo.extend_from_slice(b",notes/caf\xe9.txt");
        let staged = Command::new("git")
            .args(["update-index", "--add", "--cacheinfo"])
            .arg(OsStr::from_bytes(&cacheinfo))
            .current_dir(root.path())
            .status()
            .unwrap();
        assert!(staged.success());
        git(root.path(), &["commit", "-m", "base"]);

        let paths = revision_sources(root.path(), "HEAD")
            .unwrap()
            .into_iter()
            .map(|source| source.path)
            .collect::<Vec<_>>();

        assert_eq!(paths, [PathBuf::from("lib.rs")]);
    }

    #[test]
    fn working_tree_walk_keeps_source_modules_named_target() {
        let root = tempfile::tempdir().unwrap();
        let source_target = root.path().join("src/harness/target");
        fs::create_dir_all(&source_target).unwrap();
        fs::write(source_target.join("mod.rs"), "pub struct Kept;\n").unwrap();
        fs::create_dir_all(root.path().join("target/generated")).unwrap();
        fs::write(
            root.path().join("target/generated/ignored.rs"),
            "pub struct Ignored;\n",
        )
        .unwrap();

        let sources = working_tree_rust_sources(root.path()).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].path, Path::new("src/harness/target/mod.rs"));
    }

    #[test]
    fn source_classification_follows_conditional_external_modules() {
        let mut sources = vec![
            Source::new(
                "src/lib.rs",
                "#[cfg(feature = \"testkit\")]\nmod fixture;\n#[cfg(test)]\nmod checks;\n",
            ),
            Source::new("src/fixture.rs", "mod nested;\n"),
            Source::new("src/fixture/nested.rs", "fn helper() {}\n"),
            Source::new("src/checks.rs", "fn characterization() {}\n"),
        ];

        classify_sources(&mut sources);

        assert!(sources[0].is_production());
        assert_eq!(sources[1].kind, SourceKind::TestSupport);
        assert_eq!(sources[2].kind, SourceKind::TestSupport);
        assert!(sources[3].is_test());
    }

    #[test]
    fn cfg_composition_is_order_independent() {
        let test_then_support: syn::ItemMod = syn::parse_quote! {
            #[cfg(all(test, feature = "testkit"))]
            mod fixture;
        };
        let support_then_test: syn::ItemMod = syn::parse_quote! {
            #[cfg(all(feature = "testkit", test))]
            mod fixture;
        };
        let stacked: syn::ItemMod = syn::parse_quote! {
            #[cfg(feature = "testkit")]
            #[cfg(test)]
            mod fixture;
        };
        let production_alternative: syn::ItemMod = syn::parse_quote! {
            #[cfg(any(test, unix))]
            mod fixture;
        };

        assert_eq!(
            cfg_source_kind(&test_then_support.attrs),
            Some(SourceKind::Test)
        );
        assert_eq!(
            cfg_source_kind(&support_then_test.attrs),
            Some(SourceKind::Test)
        );
        assert_eq!(cfg_source_kind(&stacked.attrs), Some(SourceKind::Test));
        assert_eq!(cfg_source_kind(&production_alternative.attrs), None);
    }

    #[test]
    fn working_tree_walk_skips_dot_directories_and_configured_target_dirs() {
        let root = tempfile::tempdir().unwrap();
        for (relative, body) in [
            ("src/lib.rs", "pub fn kept() {}\n"),
            ("src/harness/target/mod.rs", "pub struct Kept;\n"),
            (".hidden/secret.rs", "pub fn dot_root() {}\n"),
            ("src/.cache/nested.rs", "pub fn dot_nested() {}\n"),
            (
                "target/atlas/checkout-1/src/stale.rs",
                "pub fn stale() {}\n",
            ),
            (
                "custom-target/debug/build/out.rs",
                "pub fn generated() {}\n",
            ),
            ("crates/demo/src/lib.rs", "pub fn demo() {}\n"),
            (
                "crates/demo/src/nested-target/out.rs",
                "pub fn nested() {}\n",
            ),
        ] {
            let path = root.path().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }

        let paths = working_tree_rust_sources_under_with_target(
            root.path(),
            root.path(),
            &root.path().join("custom-target"),
        )
        .unwrap()
        .into_iter()
        .map(|source| source.path)
        .collect::<Vec<_>>();
        assert_eq!(
            paths,
            [
                PathBuf::from("crates/demo/src/lib.rs"),
                PathBuf::from("crates/demo/src/nested-target/out.rs"),
                PathBuf::from("src/harness/target/mod.rs"),
                PathBuf::from("src/lib.rs"),
            ]
        );

        let scoped_paths = working_tree_rust_sources_under_with_target(
            root.path(),
            &root.path().join("crates/demo/src"),
            &root.path().join("crates/demo/src/nested-target"),
        )
        .unwrap()
        .into_iter()
        .map(|source| source.path)
        .collect::<Vec<_>>();
        assert_eq!(scoped_paths, [PathBuf::from("crates/demo/src/lib.rs")]);
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_walk_never_follows_file_or_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(outside.path().join("outside_dir")).unwrap();
        fs::write(
            outside.path().join("outside_dir/leaked.rs"),
            "pub fn dir_leak() {}\n",
        )
        .unwrap();
        fs::write(
            outside.path().join("outside_file.rs"),
            "pub fn file_leak() {}\n",
        )
        .unwrap();

        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("src")).unwrap();
        fs::write(root.path().join("src/lib.rs"), "pub fn kept() {}\n").unwrap();
        symlink(
            outside.path().join("outside_file.rs"),
            root.path().join("src/linked_file.rs"),
        )
        .unwrap();
        symlink(
            outside.path().join("outside_dir"),
            root.path().join("src/linked_dir"),
        )
        .unwrap();
        symlink(
            outside.path().join("missing.rs"),
            root.path().join("src/broken.rs"),
        )
        .unwrap();
        symlink(root.path(), root.path().join("src/cycle")).unwrap();

        let paths = working_tree_rust_sources(root.path())
            .unwrap()
            .into_iter()
            .map(|source| source.path)
            .collect::<Vec<_>>();
        assert_eq!(paths, [PathBuf::from("src/lib.rs")]);
    }
}
