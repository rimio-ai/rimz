use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use protobuf::Message;
use scip::types::{Index, Occurrence, SymbolRole, occurrence};
use serde::Serialize;

use super::modules::{BinaryTargets, crate_module_for_path, crate_path_for_source};
use super::sources::{Source, SourceKind};
use super::syntax::{FileSyntax, PubItem, SyntaxReport};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ItemKey {
    pub(super) path: PathBuf,
    pub(super) module: String,
    pub(super) name: String,
    pub(super) line: usize,
}

impl ItemKey {
    pub(super) fn new(file: &FileSyntax, item: &PubItem) -> Self {
        Self {
            path: file.path.clone(),
            module: item.module.clone(),
            name: item.name.clone(),
            line: item.line,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub(super) struct ItemRefs {
    pub(super) production: BTreeSet<String>,
    pub(super) testkit: BTreeSet<String>,
    pub(super) tests: BTreeSet<String>,
    pub(super) production_count: usize,
    pub(super) testkit_count: usize,
    pub(super) test_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct FnRef {
    pub(super) label: String,
    pub(super) line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct FunctionId {
    pub(super) path: PathBuf,
    pub(super) label: String,
    pub(super) line: usize,
}

impl FunctionId {
    pub(super) fn new(path: &Path, function: &FnRef) -> Self {
        Self {
            path: path.to_path_buf(),
            label: function.label.clone(),
            line: function.line,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Edge {
    #[serde(skip)]
    pub(super) from_path: PathBuf,
    #[serde(skip)]
    pub(super) to_path: PathBuf,
    pub(super) from: String,
    pub(super) from_line: usize,
    pub(super) from_fn: Option<FnRef>,
    pub(super) to: String,
    /// Definition line of the referenced item, so two same-named public
    /// items in one file (methods on different owners) stay distinct.
    pub(super) to_line: usize,
    pub(super) item: String,
    pub(super) site_kind: SourceKind,
    pub(super) cross_target: bool,
}

#[derive(Debug, Default)]
pub(super) struct References {
    pub(super) items: BTreeMap<ItemKey, ItemRefs>,
    pub(super) edges: Vec<Edge>,
    /// References to production functions no boundary-visible item covers,
    /// keyed to the function's own line (`FnBody::line`) in its file's
    /// module, and to private non-function items (`PrivateItem`), keyed to
    /// the item's line in its module. Only `inspect --item` on a private
    /// definition reads them.
    pub(super) fn_edges: Vec<Edge>,
}

pub(super) fn read_index(index_path: &Path) -> Result<Index> {
    let bytes = fs::read(index_path)
        .with_context(|| format!("reading SCIP index {}", index_path.display()))?;
    Index::parse_from_bytes(&bytes).with_context(|| {
        format!(
            "parsing SCIP index {} (delete the cached index and rerun Atlas to regenerate it)",
            index_path.display()
        )
    })
}

impl References {
    pub(super) fn load(
        index_path: &Path,
        syntax: &SyntaxReport,
        sources: &[Source],
    ) -> Result<Self> {
        let index = read_index(index_path)?;
        Ok(Self::from_index(&index, syntax, sources))
    }

    pub(super) fn get(&self, file: &FileSyntax, item: &PubItem) -> Option<&ItemRefs> {
        self.items.get(&ItemKey::new(file, item))
    }

    fn from_index(index: &Index, syntax: &SyntaxReport, sources: &[Source]) -> Self {
        let binaries = BinaryTargets::new(&syntax.files);
        let sources_by_path = sources
            .iter()
            .map(|source| (source.path.as_path(), source))
            .collect::<BTreeMap<_, _>>();
        let syntax_by_path = syntax
            .files
            .iter()
            .map(|file| (file.path.as_path(), file))
            .collect::<BTreeMap<_, _>>();
        let mut definitions = BTreeMap::<(PathBuf, usize), BTreeSet<&str>>::new();
        let mut occurrences = BTreeMap::<&str, Vec<ReferenceSite>>::new();

        for document in &index.documents {
            let path = normalized_document_path(&document.relative_path);
            let Some(source) = sources_by_path.get(path.as_path()).copied() else {
                continue;
            };
            let file_syntax = syntax_by_path.get(path.as_path()).copied();
            let module = crate_module_for_path(&path);
            for occurrence in &document.occurrences {
                let Some(line) = occurrence_line(occurrence) else {
                    continue;
                };
                if occurrence.symbol.is_empty() {
                    continue;
                }
                if has_role(occurrence, SymbolRole::Definition) {
                    if source.is_production() {
                        definitions
                            .entry((path.clone(), line))
                            .or_default()
                            .insert(&occurrence.symbol);
                    }
                    continue;
                }
                let site_kind = file_syntax
                    .and_then(|file| file.cfg_kind_at(line))
                    .unwrap_or(if source.is_production() {
                        SourceKind::Production
                    } else if source.is_test() {
                        SourceKind::Test
                    } else {
                        SourceKind::TestSupport
                    });
                occurrences
                    .entry(&occurrence.symbol)
                    .or_default()
                    .push(ReferenceSite {
                        path: path.clone(),
                        module: module.clone(),
                        line,
                        site_kind,
                    });
            }
        }

        let edge_to = |site: &ReferenceSite, file: &FileSyntax, module: &str, line, name: &str| {
            let from_fn = syntax_by_path
                .get(site.path.as_path())
                .and_then(|file| file.enclosing_fn(site.line))
                .map(|function| FnRef {
                    label: function.label(),
                    line: function.line,
                });
            Edge {
                from_path: site.path.clone(),
                to_path: file.path.clone(),
                from: site.module.clone(),
                from_line: site.line,
                from_fn,
                to: module.to_owned(),
                to_line: line,
                item: name.to_owned(),
                site_kind: site.site_kind,
                cross_target: crate_path_for_source(&site.path) != file.crate_path
                    || binaries.contains(&site.path) != binaries.contains(&file.path),
            }
        };
        let mut references = Self::default();
        for file in &syntax.files {
            for item in &file.pub_items {
                let Some(symbols) = definitions.get(&(file.path.clone(), item.line)) else {
                    continue;
                };
                let symbols = symbols
                    .iter()
                    .copied()
                    .filter(|symbol| descriptor_tail_matches(symbol, &item.name))
                    .collect::<BTreeSet<_>>();
                if symbols.is_empty() {
                    continue;
                }

                let mut item_refs = ItemRefs::default();
                for symbol in symbols {
                    for site in occurrences.get(symbol).into_iter().flatten() {
                        match site.site_kind {
                            SourceKind::Production => {
                                item_refs.production.insert(site.module.clone());
                                item_refs.production_count += 1;
                            }
                            SourceKind::Test => {
                                item_refs.tests.insert(site.module.clone());
                                item_refs.test_count += 1;
                            }
                            SourceKind::TestSupport => {
                                item_refs.testkit.insert(site.module.clone());
                                item_refs.testkit_count += 1;
                            }
                        }
                        references.edges.push(edge_to(
                            site,
                            file,
                            &item.module,
                            item.line,
                            &item.name,
                        ));
                    }
                }
                references.items.insert(ItemKey::new(file, item), item_refs);
            }
        }
        // Production functions no boundary-visible item covers: the first
        // definition of the function's name inside its span is its own
        // identifier. Their references feed `inspect --item` on a private
        // function and nothing else, so caller and assembly measures stay on
        // the public surface.
        for file in &syntax.files {
            let public_lines = file
                .pub_items
                .iter()
                .map(|item| item.line)
                .collect::<BTreeSet<_>>();
            for function in &file.fns {
                let span =
                    (file.path.clone(), function.line)..=(file.path.clone(), function.end_line);
                let Some((line, symbols)) =
                    definitions.range(span).find_map(|((_, line), symbols)| {
                        let symbols = symbols
                            .iter()
                            .copied()
                            .filter(|symbol| descriptor_tail_matches(symbol, &function.name))
                            .collect::<Vec<_>>();
                        (!symbols.is_empty()).then_some((*line, symbols))
                    })
                else {
                    continue;
                };
                if public_lines.contains(&line) {
                    continue;
                }
                for site in symbols
                    .into_iter()
                    .flat_map(|symbol| occurrences.get(symbol).into_iter().flatten())
                {
                    references.fn_edges.push(edge_to(
                        site,
                        file,
                        &file.module_path,
                        function.line,
                        &function.name,
                    ));
                }
            }
            for item in &file.private_items {
                let Some(symbols) = definitions.get(&(file.path.clone(), item.line)) else {
                    continue;
                };
                for site in symbols
                    .iter()
                    .copied()
                    .filter(|symbol| descriptor_tail_matches(symbol, &item.name))
                    .flat_map(|symbol| occurrences.get(symbol).into_iter().flatten())
                {
                    references.fn_edges.push(edge_to(
                        site,
                        file,
                        &item.module,
                        item.line,
                        &item.name,
                    ));
                }
            }
        }
        references
    }
}

#[derive(Debug)]
struct ReferenceSite {
    path: PathBuf,
    module: String,
    line: usize,
    site_kind: SourceKind,
}

pub(super) fn normalized_document_path(relative_path: &str) -> PathBuf {
    Path::new(relative_path)
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

pub(super) fn occurrence_line(occurrence: &Occurrence) -> Option<usize> {
    let zero_based = match occurrence.typed_range.as_ref() {
        Some(occurrence::Typed_range::SingleLineRange(range)) => range.line,
        Some(occurrence::Typed_range::MultiLineRange(range)) => range.start_line,
        Some(_) => return None,
        None => *occurrence.range.first()?,
    };
    usize::try_from(zero_based).ok()?.checked_add(1)
}

pub(super) fn has_role(occurrence: &Occurrence, role: SymbolRole) -> bool {
    occurrence.symbol_roles & role as i32 != 0
}

pub(super) fn descriptor_tail_matches(symbol: &str, name: &str) -> bool {
    ["().", "#", ".", "/"].iter().any(|suffix| {
        symbol
            .strip_suffix(suffix)
            .and_then(|head| head.strip_suffix(name))
            .is_some_and(|before| {
                before
                    .chars()
                    .next_back()
                    .is_none_or(|boundary| "/#.] `".contains(boundary))
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn occurrence(line: i32, symbol: &str, definition: bool) -> Occurrence {
        Occurrence {
            range: vec![line, 0, 1],
            symbol: symbol.to_owned(),
            symbol_roles: if definition {
                SymbolRole::Definition as i32
            } else {
                0
            },
            ..Occurrence::default()
        }
    }

    fn document(path: &str, occurrences: Vec<Occurrence>) -> scip::types::Document {
        scip::types::Document {
            relative_path: path.to_owned(),
            occurrences,
            ..scip::types::Document::default()
        }
    }

    #[test]
    fn retains_testkit_file_and_region_sites() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("src/app")).unwrap();
        for (path, text) in [
            ("src/lib.rs", "pub fn cap() {}\nmod app;\n"),
            (
                "src/app.rs",
                "#[cfg(feature = \"testkit\")]\nmod demo;\n#[cfg(feature = \"testkit\")]\nfn fixture() { crate::cap(); }\n",
            ),
            ("src/app/demo.rs", "fn demo() { crate::cap(); }\n"),
        ] {
            fs::write(root.path().join(path), text).unwrap();
        }
        let sources = super::super::sources::working_tree_rust_sources(root.path()).unwrap();
        let syntax = super::super::syntax::analyze_sources(&sources, &BTreeSet::new());
        let cap = "rust-analyzer cargo probe 0.0.0 cap().";
        let index = Index {
            documents: vec![
                document("src/lib.rs", vec![occurrence(0, cap, true)]),
                document("src/app.rs", vec![occurrence(3, cap, false)]),
                document("src/app/demo.rs", vec![occurrence(0, cap, false)]),
            ],
            ..Index::default()
        };
        let references = References::from_index(&index, &syntax, &sources);
        assert_eq!(references.edges.len(), 2);
        assert!(
            references
                .edges
                .iter()
                .all(|edge| edge.site_kind == SourceKind::TestSupport)
        );
        let item = references.items.values().next().unwrap();
        assert_eq!((item.production_count, item.test_count), (0, 0));
    }

    #[test]
    fn joins_definitions_and_classifies_production_and_test_references() {
        let sources = vec![
            Source::new(
                "crates/demo/src/lib.rs",
                "pub fn target() {}\n\n#[cfg(test)]\nmod tests {\n    fn calls_target() { super::target(); }\n}\n",
            ),
            Source::new(
                "crates/demo/src/caller.rs",
                "fn calls_target() { crate::target(); }\n",
            ),
            Source::new(
                "crates/demo/tests/public_api.rs",
                "fn calls_target() { demo::target(); }\n",
            ),
        ];
        let syntax = super::super::syntax::analyze_sources(&sources, &BTreeSet::new());
        let target = "rust-analyzer cargo demo 0.1.0 target().";
        let wrong = "rust-analyzer cargo demo 0.1.0 wrong().";
        let index = Index {
            documents: vec![
                document(
                    "./crates/demo/src/lib.rs",
                    vec![
                        occurrence(0, target, true),
                        occurrence(0, wrong, true),
                        occurrence(4, target, false),
                    ],
                ),
                document(
                    "crates/demo/src/caller.rs",
                    vec![occurrence(0, target, false), occurrence(0, wrong, false)],
                ),
                document(
                    "crates/demo/tests/public_api.rs",
                    vec![occurrence(0, target, false)],
                ),
                document("generated/untracked.rs", vec![occurrence(0, target, false)]),
            ],
            ..Index::default()
        };

        let directory = tempfile::tempdir().expect("temporary SCIP directory");
        let index_path = directory.path().join("index.scip");
        scip::write_message_to_file(&index_path, index).expect("write hand-built SCIP index");
        let references =
            References::load(&index_path, &syntax, &sources).expect("parse hand-built SCIP index");
        let (key, item_refs) = references
            .items
            .iter()
            .find(|(key, _)| key.name == "target")
            .expect("target should resolve by its definition site");
        assert_eq!(key.path, Path::new("crates/demo/src/lib.rs"));
        assert_eq!(item_refs.production, BTreeSet::from(["caller".to_owned()]));
        assert_eq!(item_refs.production_count, 1);
        assert_eq!(
            item_refs.tests,
            BTreeSet::from([String::new(), "tests::public_api".to_owned()])
        );
        assert_eq!(item_refs.test_count, 2);
        assert_eq!(references.edges.len(), 3);
        assert!(references.edges.iter().all(|edge| {
            edge.item == "target"
                && edge.to.is_empty()
                && edge.to_path == Path::new("crates/demo/src/lib.rs")
        }));
        assert_eq!(
            references
                .edges
                .iter()
                .filter(|edge| edge.site_kind == SourceKind::Test)
                .count(),
            2
        );
        let inline_test = references
            .edges
            .iter()
            .find(|edge| {
                edge.site_kind == SourceKind::Test
                    && edge.from_path == Path::new("crates/demo/src/lib.rs")
            })
            .expect("inline test reference edge");
        assert_eq!(
            inline_test.from_fn.as_ref(),
            Some(&FnRef {
                label: "calls_target".to_owned(),
                line: 5,
            })
        );
    }

    #[test]
    fn reference_edges_carry_the_enclosing_function() {
        let sources = vec![
            Source::new("crates/demo/src/target.rs", "pub fn target() {}\n"),
            Source::new(
                "crates/demo/src/lib.rs",
                "mod target;\nuse target::target;\n\nstruct Foo;\n\nimpl Foo {\n    fn run(&self) {\n        target();\n    }\n\n    #[cfg(test)]\n    fn conformance(&self) {\n        target();\n    }\n}\n",
            ),
        ];
        let syntax = super::super::syntax::analyze_sources(&sources, &BTreeSet::new());
        let target = "rust-analyzer cargo demo 0.1.0 target().";
        let index = Index {
            documents: vec![
                document(
                    "crates/demo/src/target.rs",
                    vec![occurrence(0, target, true)],
                ),
                document(
                    "crates/demo/src/lib.rs",
                    vec![
                        occurrence(1, target, false),
                        occurrence(7, target, false),
                        occurrence(12, target, false),
                    ],
                ),
            ],
            ..Index::default()
        };

        let directory = tempfile::tempdir().expect("temporary SCIP directory");
        let index_path = directory.path().join("index.scip");
        scip::write_message_to_file(&index_path, index).expect("write hand-built SCIP index");
        let references =
            References::load(&index_path, &syntax, &sources).expect("parse hand-built SCIP index");
        let use_edge = references
            .edges
            .iter()
            .find(|edge| edge.from_line == 2)
            .expect("use reference edge");
        assert_eq!(use_edge.from_fn, None);
        let method_edge = references
            .edges
            .iter()
            .find(|edge| edge.from_line == 8)
            .expect("method reference edge");
        assert_eq!(
            method_edge.from_fn.as_ref(),
            Some(&FnRef {
                label: "Foo::run".to_owned(),
                line: 7,
            })
        );
        let test_method_edge = references
            .edges
            .iter()
            .find(|edge| edge.from_line == 13)
            .expect("test method reference edge");
        assert!(test_method_edge.site_kind == SourceKind::Test);
        assert_eq!(
            test_method_edge
                .from_fn
                .as_ref()
                .map(|function| function.label.as_str()),
            Some("Foo::conformance")
        );
    }

    #[test]
    fn accepts_every_scip_descriptor_tail_used_for_public_items() {
        for symbol in ["item().", "item#", "item.", "item/"] {
            assert!(descriptor_tail_matches(symbol, "item"));
        }
        assert!(descriptor_tail_matches("crate impl#[Ctx]item().", "item"));
        for symbol in ["other().", "should_item().", "Sample#payitem."] {
            assert!(!descriptor_tail_matches(symbol, "item"), "{symbol}");
        }
    }

    #[test]
    fn typed_ranges_take_precedence_over_the_legacy_range() {
        let mut occurrence = Occurrence {
            range: vec![40, 0, 1],
            ..Occurrence::default()
        };
        occurrence.set_single_line_range(scip::types::SingleLineRange {
            line: 6,
            ..scip::types::SingleLineRange::default()
        });
        assert_eq!(occurrence_line(&occurrence), Some(7));
    }

    #[test]
    fn corrupt_scip_index_error_tells_operator_to_delete_and_rerun() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index-corrupt.scip");
        fs::write(&path, b"\xff\xffnot-a-valid-protobuf").unwrap();

        let err = read_index(&path).unwrap_err().to_string();

        assert!(err.contains(&path.display().to_string()), "{err}");
        assert!(err.contains("delete"), "{err}");
        assert!(err.contains("rerun"), "{err}");
        assert!(path.is_file(), "corrupt index must not be auto-deleted");
    }
}
