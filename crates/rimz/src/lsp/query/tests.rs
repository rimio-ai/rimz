use super::*;
use serde_json::json;

#[test]
fn typed_paths_prefer_the_current_folder_and_fold_inside_the_checkout() {
    let checkout = tempfile::tempdir().unwrap();
    let root = checkout.path();
    std::fs::create_dir(root.join("src")).unwrap();
    for file in ["lib.rs", "src/lib.rs", "root.rs"] {
        std::fs::write(root.join(file), "").unwrap();
    }
    let outside = tempfile::tempdir().unwrap();
    let absolute = outside.path().join("outside.rs");
    std::fs::write(&absolute, "").unwrap();
    let cases = [
        ("src", Path::new("lib.rs"), PathBuf::from("src/lib.rs")),
        ("src", Path::new("root.rs"), PathBuf::from("root.rs")),
        ("src", Path::new("../lib.rs"), PathBuf::from("lib.rs")),
        ("", Path::new("a/../lib.rs"), PathBuf::from("lib.rs")),
        ("src", absolute.as_path(), absolute.clone()),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(folder, path, _)| typed_path(root, Path::new(folder), path).unwrap())
        .collect();
    assert_eq!(actual, cases.map(|(_, _, expected)| expected));
}

#[test]
fn typed_paths_report_each_distinct_reading_and_outside_paths() {
    let root = Path::new("/checkout");
    let cases = [
        (
            "src",
            "gone.rs",
            "file not found: gone.rs; looked in current folder: src/gone.rs; checkout root: gone.rs; relative paths are read from the current folder when it is inside the checkout, then the checkout root",
        ),
        (
            "",
            "gone.rs",
            "file not found: gone.rs; looked in checkout root: gone.rs; relative paths are read from the current folder when it is inside the checkout, then the checkout root",
        ),
        (
            "src",
            "../gone.rs",
            "file not found: ../gone.rs; looked in current folder: gone.rs; checkout root: leaves the checkout; relative paths are read from the current folder when it is inside the checkout, then the checkout root",
        ),
        (
            "src",
            "../../gone.rs",
            "file not found: ../../gone.rs; looked in current folder: leaves the checkout; relative paths are read from the current folder when it is inside the checkout, then the checkout root",
        ),
        (
            "src",
            "/missing-rimz-lsp-file.rs",
            "file not found: /missing-rimz-lsp-file.rs; looked in absolute path: /missing-rimz-lsp-file.rs",
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(folder, path, _)| {
            typed_path(root, Path::new(folder), Path::new(path)).map_err(|error| error.to_string())
        })
        .collect();
    assert_eq!(actual, cases.map(|(_, _, error)| Err(error.to_owned())));
}

#[test]
fn typed_targets_rewrite_paths_but_preserve_the_symbol_grammar_and_suffix_fallback() {
    let checkout = tempfile::tempdir().unwrap();
    let root = checkout.path();
    for folder in ["src", "with space"] {
        std::fs::create_dir(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("lib.rs"), "").unwrap();
    }
    let position = Position {
        line: 1,
        character: 2,
    };
    let cases = [
        (
            "src",
            Verb::Hover,
            "lib.rs:2:3",
            Target::Position {
                path: "src/lib.rs".into(),
                position,
            },
        ),
        (
            "src",
            Verb::Symbols,
            "lib.rs",
            Target::File("src/lib.rs".into()),
        ),
        (
            "src",
            Verb::Def,
            "lib.rs::Type::method",
            Target::Symbol("src/lib.rs::Type::method".into()),
        ),
        (
            "src",
            Verb::Def,
            "gone.rs::Type::method",
            Target::Symbol("gone.rs::Type::method".into()),
        ),
        (
            "with space",
            Verb::Def,
            "lib.rs::Type::method",
            Target::Symbol("lib.rs::Type::method".into()),
        ),
        (
            "src",
            Verb::Def,
            "Type::method",
            Target::Symbol("Type::method".into()),
        ),
        ("src", Verb::Find, "lib.rs", Target::Find("lib.rs".into())),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(folder, verb, raw, _)| {
            Target::parse(*verb, raw)
                .unwrap()
                .resolve_path(root, Path::new(folder))
                .unwrap()
        })
        .collect();
    assert_eq!(actual, cases.map(|(_, _, _, expected)| expected));
}

#[test]
fn typed_position_and_file_misses_fail_before_server_selection() {
    let actual: Vec<_> = [(Verb::Hover, "gone.rs:1:1"), (Verb::Symbols, "gone.rs")]
        .map(|(verb, raw)| {
            Target::parse(verb, raw)
                .unwrap()
                .resolve_path(Path::new("/checkout"), Path::new("src"))
                .map_err(|error| error.to_string())
        })
        .into();
    let expected = "file not found: gone.rs; looked in current folder: src/gone.rs; checkout root: gone.rs; relative paths are read from the current folder when it is inside the checkout, then the checkout root";
    assert_eq!(actual, [Err(expected.to_owned()), Err(expected.to_owned())]);
}

fn range() -> Value {
    json!({"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 6}})
}

fn twin(name: &str, file: &str, container: Option<&str>, line: u32) -> SymbolInformation {
    serde_json::from_value(json!({"name":name,"kind":12,"containerName":container,"location":{"uri":format!("file:///checkout/src/{file}.rs"),"range":{"start":{"line":line,"character":0},"end":{"line":line,"character":4}}}})).unwrap()
}

#[test]
fn written_containers_prefer_direct_items_without_losing_skipping() {
    let root = Path::new("/checkout");
    for file in ["a", "crate_root/a"] {
        let symbols = vec![
            twin("load", file, None, 1),
            twin("load", file, Some("tests"), 3),
        ];
        for name in [format!("src/{file}.rs::load"), "a::load".into()] {
            let matches = resolve_symbol(root, &name, serde_json::to_value(&symbols).unwrap())
                .unwrap()
                .into_symbols();
            let preferred = prefer_exact(root, &name, matches).unwrap();
            assert_eq!(preferred.len(), 1, "{name}");
            assert_eq!(preferred[0].location.range.start.line, 1);
        }
        for name in ["load", "crate_root::load"] {
            if file == "a" && name == "crate_root::load" {
                continue;
            }
            let matches = resolve_symbol(root, name, serde_json::to_value(&symbols).unwrap())
                .unwrap()
                .into_symbols();
            assert_eq!(
                prefer_exact(root, name, matches).unwrap().len(),
                2,
                "{name}"
            );
        }
        let nested = prefer_exact(root, "a::load", vec![symbols[1].clone()]).unwrap();
        assert_eq!(nested.len(), 1);
        assert_eq!(nested[0].container_name.as_deref(), Some("tests"));
    }
    let mut field = twin("subagents", "json", Some("StatsJson"), 3);
    field.kind = 8;
    let symbols = vec![twin("subagents", "json", None, 1), field];
    for (name, kind) in [
        ("src/json.rs::subagents", 12),
        ("json.rs::StatsJson::subagents", 8),
    ] {
        let matches = resolve_symbol(root, name, serde_json::to_value(&symbols).unwrap())
            .unwrap()
            .into_symbols();
        let preferred = prefer_exact(root, name, matches).unwrap();
        assert_eq!(preferred.len(), 1);
        assert_eq!(preferred[0].kind, kind);
    }
}

fn twin_outline() -> Symbols {
    let node = |name, line, children| json!({"name":name,"kind":12,"range":{"start":{"line":line,"character":0},"end":{"line":line+1,"character":8}},"selectionRange":{"start":{"line":line,"character":0},"end":{"line":line,"character":4}},"children":children});
    serde_json::from_value(json!([
        node("load", 1, json!([])),
        node("tests", 2, json!([node("load", 3, json!([]))])),
        node("impl Store<T>", 4, json!([node("open", 5, json!([]))])),
        node(
            "impl Trait for Store<T>",
            6,
            json!([node("open", 7, json!([]))])
        )
    ]))
    .unwrap()
}

#[test]
fn enrichment_recovers_outline_ancestors_atomically() {
    let uri = "file:///checkout/src/a.rs".to_owned();
    let mut symbols = vec![
        twin("load", "a", None, 1),
        twin("load", "a", None, 3),
        twin("open", "a", Some("wrong"), 5),
        twin("open", "a", None, 7),
    ];
    let outlines = BTreeMap::from([(uri.clone(), twin_outline())]);
    assert!(enrich_containers(&mut symbols, &outlines));
    assert_eq!(
        symbols
            .iter()
            .map(|symbol| symbol.container_name.as_deref())
            .collect::<Vec<_>>(),
        [None, Some("tests"), Some("Store"), Some("Store")]
    );
    let mut tuple_outline = twin_outline();
    let Symbols::Tree(nodes) = &mut tuple_outline else {
        panic!("hierarchical fixture");
    };
    for (ancestor, name, line) in [
        ("impl Trait for (Tuple, u8)", "missing", 99),
        ("<anonymous>", "generated", 100),
    ] {
        nodes.push(
            serde_json::from_value(json!({
                "name":ancestor,"kind":19,"range":range(),
                "selectionRange":range(),"children":[{
                    "name":name,"kind":12,"range":range(),
                    "selectionRange":{
                        "start":{"line":line,"character":0},"end":{"line":line,"character":4}
                    }
                }]
            }))
            .unwrap(),
        );
    }
    let mut partial = vec![
        twin("load", "a", Some("unchanged"), 3),
        twin("missing", "a", Some("wrong"), 99),
        twin("generated", "a", Some("anonymous"), 100),
    ];
    let enriched = enrich_containers(
        &mut partial,
        &BTreeMap::from([(uri.clone(), tuple_outline)]),
    );
    assert_eq!(
        (
            enriched,
            partial
                .iter()
                .map(|symbol| symbol.container_name.as_deref())
                .collect::<Vec<_>>()
        ),
        (
            true,
            vec![Some("tests"), Some("(Tuple, u8)"), Some("anonymous")]
        )
    );
    for outlines in [
        BTreeMap::new(),
        BTreeMap::from([(uri.clone(), Symbols::Flat(symbols.clone()))]),
        BTreeMap::from([(uri, twin_outline())]),
    ] {
        let mut partial = vec![
            twin("load", "a", Some("unchanged"), 3),
            twin("missing", "a", None, 99),
        ];
        let before = serde_json::to_value(&partial).unwrap();
        assert!(!enrich_containers(&mut partial, &outlines));
        assert_eq!(serde_json::to_value(partial).unwrap(), before);
    }
}

#[test]
fn enriched_names_preserve_rematch_and_preference_beside_non_path_self_types() {
    let node = |name, start, end, children| {
        json!({
            "name":name,"kind":12,
            "range":{"start":{"line":start,"character":0},"end":{"line":end,"character":0}},
            "selectionRange":{
                "start":{"line":start,"character":0},"end":{"line":start,"character":4}
            },"children":children
        })
    };
    let outline = serde_json::from_value(json!([
        node("load", 1, 2, json!([])),
        node(
            "tests",
            2,
            6,
            json!([
                node("impl Foo", 3, 5, json!([node("x", 4, 5, json!([]))])),
                node("load", 5, 6, json!([]))
            ])
        ),
        node(
            "impl Trait for (Tuple, u8)",
            6,
            9,
            json!([node("x", 7, 8, json!([])), node("load", 8, 9, json!([]))])
        )
    ]))
    .unwrap();
    let outlines = BTreeMap::from([("file:///checkout/src/a.rs".into(), outline)]);
    let xs = vec![
        twin("x", "a", Some("Foo"), 4),
        twin("x", "a", Some("(Tuple, u8)"), 7),
    ];
    let loads = vec![
        twin("load", "a", None, 1),
        twin("load", "a", None, 5),
        twin("load", "a", Some("(Tuple, u8)"), 8),
    ];
    let unique_line = |resolution| match resolution {
        Some(SymbolResolution::Unique(symbol)) => Some(symbol.location.range.start.line),
        _ => None,
    };
    let root = Path::new("/checkout");
    let mut enriched_xs = xs.clone();
    let enriched = enrich_containers(&mut enriched_xs, &outlines);
    let x_line = unique_line(rematch_enriched(root, "a::tests::Foo::x", &xs, &outlines).unwrap());
    let load_line = unique_line(rematch_enriched(root, "a::load", &loads, &outlines).unwrap());
    assert_eq!(
        (
            enriched,
            enriched_xs
                .iter()
                .map(|symbol| symbol.container_name.as_deref())
                .collect::<Vec<_>>(),
            x_line,
            load_line
        ),
        (
            true,
            vec![Some("tests::Foo"), Some("(Tuple, u8)")],
            Some(4),
            Some(1)
        )
    );
}

#[test]
fn enriched_twin_names_resolve_to_their_own_items() {
    let root = Path::new("/checkout");
    let indexed = vec![twin("load", "a", None, 1), twin("load", "a", None, 3)];
    let mut enriched = indexed.clone();
    let outline = twin_outline();
    assert!(enrich_containers(
        &mut enriched,
        &BTreeMap::from([("file:///checkout/src/a.rs".into(), twin_outline())])
    ));
    let names = enriched
        .iter()
        .map(|symbol| Candidate::new(root, symbol).unwrap().name)
        .collect::<Vec<_>>();
    assert_eq!(names, ["a::load", "a::tests::load"]);
    let matches = resolve_symbol(root, &names[0], serde_json::to_value(&indexed).unwrap())
        .unwrap()
        .into_symbols();
    let mut matches = matches;
    assert!(enrich_containers(
        &mut matches,
        &BTreeMap::from([("file:///checkout/src/a.rs".into(), twin_outline())])
    ));
    assert_eq!(
        prefer_exact(root, &names[0], matches).unwrap()[0]
            .location
            .range
            .start
            .line,
        1
    );
    assert!(matches!(
        resolve_symbol(root, &names[1], serde_json::to_value(&indexed).unwrap()).unwrap(),
        SymbolResolution::Missing { .. }
    ));
    let candidates = outline_candidates("file:///checkout/src/a.rs", "load", &outline);
    let members = match_symbols(root, &names[1], candidates)
        .unwrap()
        .into_symbols();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].location.range.start.line, 3);
    assert_eq!(Candidate::new(root, &members[0]).unwrap().name, names[1]);
}

#[test]
fn enriched_methods_rematch_qualified_names_and_file_filters() {
    let root = Path::new("/checkout");
    let node = |name, line, children| json!({"name":name,"kind":12,"range":{"start":{"line":line,"character":0},"end":{"line":line+1,"character":8}},"selectionRange":{"start":{"line":line,"character":0},"end":{"line":line,"character":4}},"children":children});
    let outline = json!([
        node("impl Real", 0, json!([node("x", 1, json!([]))])),
        node(
            "tests",
            2,
            json!([
                node("impl Fake", 3, json!([node("x", 4, json!([]))])),
                node("impl Other", 5, json!([node("x", 6, json!([]))])),
                node("load", 7, json!([]))
            ])
        )
    ]);
    let mut indexed = vec![
        twin("x", "a", Some("Real"), 1),
        twin("x", "a", Some("Fake"), 4),
        twin("x", "a", Some("Other"), 6),
        twin("x", "b", Some("Fake"), 4),
    ];
    let outlines = BTreeMap::from([
        (
            "file:///checkout/src/a.rs".into(),
            serde_json::from_value(outline.clone()).unwrap(),
        ),
        (
            "file:///checkout/src/b.rs".into(),
            serde_json::from_value(outline).unwrap(),
        ),
    ]);
    for name in ["a::tests::Fake::x", "src/a.rs::tests::Fake::x"] {
        let SymbolResolution::Missing { candidates } =
            resolve_symbol(root, name, serde_json::to_value(&indexed).unwrap()).unwrap()
        else {
            panic!("the workspace index omits the inline module");
        };
        let rematched = rematch_enriched(root, name, &candidates, &outlines).unwrap();
        assert!(
            matches!(rematched, Some(SymbolResolution::Unique(_))),
            "{name}"
        );
        let Some(SymbolResolution::Unique(symbol)) = rematched else {
            unreachable!()
        };
        assert_eq!(symbol.location.uri, "file:///checkout/src/a.rs");
        assert_eq!(symbol.location.range.start.line, 4);
        assert_eq!(
            Candidate::new(root, &symbol).unwrap().name,
            "a::tests::Fake::x"
        );
    }
    let Some(SymbolResolution::Ambiguous(symbols)) =
        rematch_enriched(root, "a::tests::x", &indexed, &outlines).unwrap()
    else {
        panic!("skipping qualifiers must retain both nested methods")
    };
    assert_eq!(symbols.len(), 2);
    for name in ["src/absent.rs::tests::Fake::x", "a::absent::Fake::x"] {
        assert!(
            rematch_enriched(root, name, &indexed, &outlines)
                .unwrap()
                .is_none()
        );
    }
    assert!(
        rematch_enriched(root, "a::tests::x", &indexed, &BTreeMap::new())
            .unwrap()
            .is_none()
    );
    indexed = vec![twin("load", "a", None, 7)];
    assert!(matches!(
        rematch_enriched(root, "a::tests::load", &indexed, &outlines).unwrap(),
        Some(SymbolResolution::Unique(_))
    ));
}

#[test]
fn rematch_candidates_narrow_to_written_files_and_module_prefixes() {
    let root = Path::new("/checkout");
    let mut candidates = vec![
        twin("x", "crate_root/a", Some("Real"), 1),
        twin("x", "crate_root/a", Some("Fake"), 4),
    ];
    candidates.extend((0..21).map(|n| twin("x", &format!("other{n}"), Some("Fake"), 4)));
    for name in [
        "src/crate_root/a.rs::tests::Fake::x",
        "a.rs::tests::Fake::x",
        "crate_root::a::tests::Fake::x",
        "a::tests::Fake::x",
    ] {
        let narrowed = narrow_candidates(root, name, &candidates).unwrap();
        assert_eq!(narrowed.len(), 2, "{name}");
        assert!(
            narrowed
                .iter()
                .all(|symbol| symbol.location.uri.ends_with("/crate_root/a.rs"))
        );
        let outlines = BTreeMap::from([("file:///checkout/src/crate_root/a.rs".into(),
            serde_json::from_value(json!([{
                "name":"tests","kind":2,"range":range(),"selectionRange":range(),"children":[{
                    "name":"impl Fake","kind":5,"range":range(),"selectionRange":range(),"children":[{
                        "name":"x","kind":6,"range":range(),"selectionRange":{"start":{"line":4,"character":0},"end":{"line":4,"character":1}},"children":[]
                    }]
                }]
            }, {"name":"x","kind":6,"range":range(),"selectionRange":{"start":{"line":1,"character":0},"end":{"line":1,"character":1}},"children":[]}])).unwrap()
        )]);
        let Some(SymbolResolution::Unique(symbol)) =
            rematch_enriched(root, name, &narrowed, &outlines).unwrap()
        else {
            panic!("the irrelevant files must not cancel enrichment")
        };
        assert_eq!(symbol.location.range.start.line, 4);
    }
    for name in ["absent::tests::Fake::x", "absent.rs::tests::Fake::x"] {
        assert!(
            narrow_candidates(root, name, &candidates)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn module_narrowing_keeps_overlapping_file_module_prefixes() {
    let root = Path::new("/checkout");
    let candidates = vec![
        twin("x", "a", Some("Fake"), 4),
        twin("x", "a/tests", Some("Fake"), 4),
        twin("x", "a/other", Some("Fake"), 4),
    ];
    let narrowed = narrow_candidates(root, "a::tests::Fake::x", &candidates).unwrap();
    assert_eq!(narrowed.len(), 2);
    assert_eq!(narrowed[0].location.uri, candidates[0].location.uri);
    assert_eq!(narrowed[1].location.uri, candidates[1].location.uri);
}

#[test]
fn outline_candidates_recover_whole_files_and_selection_positions() {
    let node = |name, kind, line, children| json!({"name":name,"kind":kind,"range":range(),"selectionRange":{"start":{"line":line,"character":0},"end":{"line":line,"character":4}},"children":children});
    let outline = json!([
        node(
            "Type",
            23,
            3,
            json!([node(
                "field",
                8,
                4,
                json!([node("grandchild", 8, 5, json!([]))])
            )])
        ),
        node("impl Type", 19, 6, json!([node("method", 6, 7, json!([]))])),
        node(
            "Enum",
            10,
            8,
            json!([node(
                "Variant",
                22,
                9,
                json!([node("field", 8, 10, json!([]))])
            )])
        )
    ]);
    let outline: Symbols = serde_json::from_value(outline).unwrap();
    let root = Path::new("/checkout");
    for (name, member_line, qualified) in [
        ("field", 4, "module::Type::field"),
        ("field", 10, "module::Enum::Variant::field"),
        ("grandchild", 5, "Type::grandchild"),
        ("method", 7, "Type::method"),
    ] {
        let candidates = outline_candidates("file:///checkout/src/module.rs", name, &outline);
        let resolution = match_symbols(root, qualified, candidates).unwrap();
        assert!(
            matches!(resolution, SymbolResolution::Unique(_)),
            "{qualified}"
        );
        let members = resolution.into_symbols();
        assert_eq!(members.len(), 1);
        assert_eq!(
            members[0].location.range.start,
            Position {
                line: member_line,
                character: 0
            }
        );
        let printed = Candidate::new(root, &members[0]).unwrap().name;
        assert!(matches!(
            match_symbols(root, &printed, members).unwrap(),
            SymbolResolution::Unique(_)
        ));
    }
    assert!(outline_candidates("file:///checkout/src/module.rs", "nosuch", &outline).is_empty());
    let outline = serde_json::from_value(json!([
        node("impl Real", 19, 1, json!([node("x", 6, 2, json!([]))])),
        node(
            "impl Trait for (Real, u8)",
            19,
            3,
            json!([node("x", 6, 4, json!([]))])
        )
    ]))
    .unwrap();
    let candidates = outline_candidates("file:///checkout/src/b.rs", "x", &outline);
    let count = candidates.len();
    let ambiguous = matches!(
        match_preferred_symbols(root, "src/b.rs::x", candidates).unwrap(),
        Some(SymbolResolution::Ambiguous(_))
    );
    assert_eq!((count, ambiguous), (2, true));
}

#[test]
fn outline_candidates_keep_flat_server_containers() {
    let symbols = vec![
        twin("field", "a", Some("Type"), 4),
        twin("other", "a", None, 5),
    ];
    let candidates = outline_candidates(
        "file:///checkout/src/a.rs",
        "field",
        &Symbols::Flat(symbols),
    );
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].container_name.as_deref(), Some("Type"));
    assert_eq!(candidates[0].location.range.start.line, 4);
}

#[test]
fn outline_candidates_reduce_generic_and_trait_impl_ancestors() {
    let node = |name, children| json!({"name":name,"kind":6,"range":range(),"selectionRange":range(),"children":children});
    let outline = serde_json::from_value(json!([
        node("impl<T> super::Type<T>", json!([node("method", json!([]))])),
        node("impl Trait for Type", json!([node("method", json!([]))]))
    ]))
    .unwrap();
    let candidates = outline_candidates("file:///checkout/src/a.rs", "method", &outline);
    assert_eq!(
        candidates
            .iter()
            .map(|symbol| symbol.container_name.as_deref())
            .collect::<Vec<_>>(),
        [Some("super::Type"), Some("Type")]
    );
    let cases: &[(&str, &[Option<&str>])] = &[
        ("extern", &[None]),
        ("extern \"C\"", &[None]),
        ("extern \"C-unwind\"", &[None]),
        ("impl Trait for (Tuple, u8)", &[Some("(Tuple, u8)")]),
        ("impl Trait for [u8; 4]", &[Some("[u8; 4]")]),
        ("impl Trait for 0Type", &[Some("0Type")]),
        ("impl Trait for Type::", &[Some("Type::")]),
        ("impl dyn A + Send", &[Some("dyn A + Send")]),
        ("impl Trait for fn(u8) -> R", &[Some("fn(u8) -> R")]),
        ("impl Trait for Foo<fn() -> u8>", &[Some("Foo")]),
        ("<anonymous>", &[]),
        ("impl Trait for &'a Type", &[Some("Type")]),
        ("impl Trait for dyn Type", &[Some("Type")]),
        ("impl Trait for r#mod::r#type", &[Some("r#mod::r#type")]),
        ("impl Trait for caf\u{e9}::Type", &[Some("caf\u{e9}::Type")]),
        ("Trait", &[Some("Trait")]),
        ("outer", &[Some("outer")]),
        ("Enum::Variant", &[Some("Enum::Variant")]),
        ("tests", &[Some("tests")]),
    ];
    for (ancestor, expected) in cases {
        let outline =
            serde_json::from_value(json!([node(ancestor, json!([node("member", json!([]))]))]))
                .unwrap();
        let candidates = outline_candidates("file:///checkout/src/a.rs", "member", &outline);
        assert_eq!(
            candidates
                .iter()
                .map(|symbol| symbol.container_name.as_deref())
                .collect::<Vec<_>>(),
            *expected,
            "{ancestor}"
        );
    }
}

#[test]
fn configured_but_absent_server_has_neutral_reason() {
    let config = serde_json::from_value(serde_json::json!({"command": ["server"], "extensions": ["rs"], "root-markers": ["Cargo.toml"]})).unwrap();
    let error = select(
        Path::new("/no-refusal-record"),
        &[],
        &BTreeMap::from([("rust".into(), config)]),
        Some("rust"),
        None,
        Some(Surface::Cli),
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "no language server for /no-refusal-record (not running); use grep"
    );
}

#[test]
fn missing_source_does_not_discard_locations() {
    let result = render_with_source(
        Surface::Cli,
        Verb::Refs,
        Path::new("/checkout"),
        None,
        json!([{"uri": "file:///checkout/gone.rs", "range": range()}]),
        ListOptions::default(),
        &BTreeSet::new(),
        |_, _| Err(LspErr::Protocol("missing line".into())),
        |_| Ok(json!(null)),
    );
    assert_eq!(result.unwrap(), "gone.rs\n  2:3\n");
}

#[test]
fn no_tests_filters_before_limit_and_looks_up_each_surviving_file_once() {
    for (verb, noun) in [(Verb::Refs, "references"), (Verb::Callers, "callers")] {
        let span = |start, end| json!({"start":{"line":start,"character":0},"end":{"line":end,"character":0}});
        let mut items = Vec::new();
        for (path, line) in [
            ("tests/a.rs", 0),
            ("src/tests.rs", 0),
            ("src/client_tests.rs", 0),
            ("src/testkit/mod.rs", 0),
            ("src/sidebar/test_support.rs", 0),
            ("src/lib.rs", 10),
            ("src/lib.rs", 19),
            ("src/lib.rs", 20),
            ("src/lib.rs", 30),
            ("src/lib.rs", 32),
            ("src/lib.rs", 36),
            ("src/contest.rs", 0),
        ] {
            let uri = format!("file:///checkout/{path}");
            let range = span(line, line + 1);
            items.push(if verb == Verb::Refs {
                json!({"uri":uri,"range":range})
            } else {
                json!({"from":{"uri":uri,"range":range,"selectionRange":range,"name":"work","kind":12}})
            });
        }
        let mut looked_up = Vec::new();
        let output = render_with_source(
            Surface::Cli,
            verb,
            Path::new("/checkout"),
            None,
            json!(items),
            ListOptions {
                external: false,
                limit: NonZeroUsize::new(1),
                no_tests: true,
            },
            &BTreeSet::new(),
            |_, _| Ok("source".into()),
            |uri| {
                looked_up.push(uri.to_owned());
                Ok(json!([{"name":"outer","kind":2,"range":span(0, 40),"selectionRange":span(0, 1),"children":[{"name":"unit_tests","kind":2,"range":span(10, 20),"selectionRange":span(10, 11)},{"name":"testkit","kind":2,"range":span(31, 34),"selectionRange":span(31, 32)},{"name":"test_support","kind":2,"range":span(35, 38),"selectionRange":span(35, 36)}]}]))
            },
        ).unwrap();
        assert!(
            output.starts_with(&format!("3 {noun} (showing 1)\n")),
            "{output}"
        );
        assert!(
            output.ends_with(&format!(
                "9 test {noun} hidden; drop --no-tests to show them\n"
            )),
            "{output}"
        );
        assert_eq!(
            looked_up,
            [
                "file:///checkout/src/contest.rs",
                "file:///checkout/src/lib.rs"
            ]
        );
    }
}

#[test]
fn definition_link_spans_preserve_selection_and_fallbacks() {
    let selection = json!({"start":{"line":123,"character":11},"end":{"line":123,"character":15}});
    for (span, suffix) in [
        (
            Some(json!({"start":{"line":119,"character":0},"end":{"line":183,"character":1}})),
            " (120-184)",
        ),
        (Some(selection.clone()), ""),
        (
            Some(json!({"start":{"line":0,"character":0},"end":{"line":0,"character":0}})),
            "",
        ),
        (None, ""),
    ] {
        let mut link =
            json!({"targetUri":"file:///checkout/lib.rs","targetSelectionRange":selection});
        if let Some(span) = span {
            link["targetRange"] = span;
        }
        for verb in [Verb::Def, Verb::Impl] {
            let rendered = render_with_source(
                Surface::Cli,
                verb,
                Path::new("/checkout"),
                None,
                link.clone(),
                ListOptions::default(),
                &BTreeSet::new(),
                |_, _| Ok("fn work() {".into()),
                |_| panic!("no symbols needed"),
            )
            .unwrap();
            assert_eq!(
                rendered,
                if verb == Verb::Def {
                    format!("lib.rs:124:12{suffix}  fn work() {{\n")
                } else {
                    "lib.rs\n  124:12  fn work() {\n".into()
                }
            );
        }
    }
}

#[test]
fn dirty_locations_never_read_disk_source() {
    let dirty = BTreeSet::from(["file:///checkout/gone.rs".to_owned()]);
    for verb in [Verb::Def, Verb::Refs, Verb::Impl] {
        let mut consulted = Vec::new();
        let rendered = render_with_source(
            Surface::Cli,
            verb,
            Path::new("/checkout"),
            None,
            json!([{"uri": "file:///checkout/clean.rs", "range": range()}, {"targetUri": "file:///checkout/gone.rs", "targetSelectionRange": range(), "targetRange":{"start":{"line":0,"character":0},"end":{"line":9,"character":1}}}]),
            ListOptions::default(),
            &dirty,
            |uri, _| {
                consulted.push(uri.to_owned());
                Ok("disk source".into())
            },
            |_| { assert_eq!(verb, Verb::Refs); Ok(json!([])) },
        )
        .unwrap();
        assert_eq!(
            rendered,
            if verb == Verb::Def {
                "clean.rs:2:3  disk source\ngone.rs:2:3 (1-10)  (unsaved in editor)\n"
            } else {
                "clean.rs\n  2:3  disk source\ngone.rs\n  2:3  (unsaved in editor)\n"
            }
        );
        assert_eq!(consulted, ["file:///checkout/clean.rs"]);
    }
}

#[test]
fn no_tests_keeps_scope_and_module_kind_and_handles_flat_outlines() {
    let location = |uri: &str| json!({"uri":uri,"range":range()});
    for external in [false, true] {
        let mut looked_up = Vec::new();
        let output = render_with_source(
            Surface::Cli,
            Verb::Refs,
            Path::new("/checkout"),
            None,
            json!([location("file:///outside/tests/a.rs"), location("file:///checkout/lib.rs"), location("file:///checkout/functions.rs")]),
            ListOptions {
                external,
                limit: None,
                no_tests: true,
            },
            &BTreeSet::new(),
            |_, _| Ok("source".into()),
            |uri| {
                looked_up.push(uri.to_owned());
                Ok(json!([{"name":"tests","kind":if uri.ends_with("/lib.rs") {2} else {12},"location":location(uri)}]))
            },
        ).unwrap();
        assert!(
            output.starts_with("functions.rs\n  2:3  source\n"),
            "{output}"
        );
        assert!(
            output.ends_with(&format!(
                "{} test references hidden; drop --no-tests to show them\n",
                if external { 2 } else { 1 }
            )),
            "{output}"
        );
        assert_eq!(output.contains("outside the checkout hidden"), !external);
        assert_eq!(looked_up.len(), 2);
    }
    let output = render_with_source(
        Surface::Cli,
        Verb::Refs,
        Path::new("/checkout"),
        None,
        json!([location("file:///checkout/tests/a.rs")]),
        ListOptions {
            no_tests: true,
            ..ListOptions::default()
        },
        &BTreeSet::new(),
        |_, _| panic!("hidden source"),
        |_| panic!("path excluded"),
    )
    .unwrap();
    assert_eq!(
        output,
        "no results\n1 test references hidden; drop --no-tests to show them\n"
    );
    let output = render_with_source(
        Surface::Cli,
        Verb::Refs,
        Path::new("/srv/tests/checkout"),
        None,
        json!([location("file:///srv/tests/checkout/lib.rs")]),
        ListOptions {
            no_tests: true,
            ..ListOptions::default()
        },
        &BTreeSet::new(),
        |_, _| Ok("source".into()),
        |_| Ok(json!(null)),
    )
    .unwrap();
    assert_eq!(output, "lib.rs\n  2:3  source\n");
}

#[test]
fn document_keys_normalize_file_spellings() {
    for (left, right) in [
        ("file:///a/b%40c/u.rs", "file:///a/b@c/u.rs"),
        ("file:///a/%c3%a9.rs", "file:///a/%C3%A9.rs"),
        ("FILE:///a/u.rs", "file:///a/u.rs"),
        ("file://localhost/a/u.rs", "file:///a/u.rs"),
    ] {
        assert_eq!(DocumentKey::new(left), DocumentKey::new(right));
    }
    let distinct = [
        "file:///C:/u.rs",
        "file:///c:/u.rs",
        "untitled:x",
        "not a uri",
    ];
    for left in distinct {
        for right in distinct {
            assert_eq!(
                DocumentKey::new(left) == DocumentKey::new(right),
                left == right
            );
        }
    }
}

#[test]
fn dirty_locations_match_equivalent_uri_spellings() {
    for (dirty, location) in [
        (
            "file:///checkout/b%40c/lib.rs",
            "file:///checkout/b@c/lib.rs",
        ),
        ("file:///checkout/%c3%a9.rs", "file:///checkout/%C3%A9.rs"),
    ] {
        for verb in [Verb::Def, Verb::Refs, Verb::Impl] {
            let rendered = render_with_source(
                Surface::Cli,
                verb,
                Path::new("/checkout"),
                None,
                json!([{"uri": location, "range": range()}]),
                ListOptions::default(),
                &BTreeSet::from([dirty.to_owned()]),
                |_, _| panic!("dirty location must not read disk"),
                |_| {
                    assert_eq!(verb, Verb::Refs);
                    Ok(json!([]))
                },
            )
            .unwrap();
            assert!(rendered.contains("(unsaved in editor)"));
        }
    }
}

#[test]
fn qualified_symbols_match_their_container() {
    let symbol = |container| json!({"name": "method", "containerName": container, "kind": 12, "location": {"uri": "file:///checkout/lib.rs", "range": range()}});
    assert!(matches!(
        resolve_symbol(
            Path::new("/checkout"),
            "Type::method",
            json!([symbol("Type"), symbol("Other")])
        )
        .unwrap(),
        SymbolResolution::Unique(_)
    ));
    assert!(matches!(
        resolve_symbol(
            Path::new("/checkout"),
            "module::Type::method",
            json!([symbol("Type"), symbol("Other")])
        )
        .unwrap(),
        SymbolResolution::Missing { .. }
    ));
    let mut located = symbol("Type<'a>");
    located["location"]["uri"] = json!("file:///checkout/module.rs");
    assert!(matches!(
        resolve_symbol(
            Path::new("/checkout"),
            "module::Type::method",
            json!([located])
        )
        .unwrap(),
        SymbolResolution::Unique(_)
    ));
}

#[test]
fn qualified_module_names_and_grammar_resolve() {
    for (written, name, file, container) in [
        (
            "launch_reminders::render",
            "render",
            "harness/launch_reminders.rs",
            None,
        ),
        (
            "harness::launch_reminders::render",
            "render",
            "harness/launch_reminders.rs",
            None,
        ),
        (
            "rimz::harness::launch_reminders::render",
            "render",
            "harness/launch_reminders.rs",
            None,
        ),
        (
            "crate::harness::launch_reminders::render",
            "render",
            "harness/launch_reminders.rs",
            None,
        ),
        (
            "lsp::resolve_symbol",
            "resolve_symbol",
            "lsp/query.rs",
            None,
        ),
        ("render()", "render", "harness/launch_reminders.rs", None),
        ("proc::user_shell", "user_shell", "proc/mod.rs", None),
        ("Type::method", "method", "store/mod.rs", Some("Type<'a>")),
        (
            "store::Type::method",
            "method",
            "store/mod.rs",
            Some("Type<'a>"),
        ),
        (
            "super::self::crate::store::Type<Vec<other::Item>>::method()",
            "method",
            "store/mod.rs",
            Some("Type<'a>"),
        ),
    ] {
        let symbol = json!({"name": name, "kind": 12, "containerName": container, "location": {"uri": format!("file:///checkout/crates/rimz/src/{file}"), "range": range()}});
        assert!(
            matches!(
                resolve_symbol(Path::new("/checkout"), written, json!([symbol])).unwrap(),
                SymbolResolution::Unique(_)
            ),
            "{written}"
        );
    }
    assert_eq!(
        ["Foo<fn() -> u8>", "fn(u8) -> R"].map(without_generics),
        ["Foo", "fn(u8) -> R"]
    );
}

fn render_ambiguous(root: &Path, name: &str, symbols: &[SymbolInformation]) -> Result<String> {
    render_outcome(
        root,
        &Output::Ambiguous {
            unresolved: 0,
            name: name.into(),
            symbols: symbols.to_vec(),
        },
        false,
    )
}

#[test]
fn qualified_names_start_at_rust_target_directories_and_round_trip() {
    let root = Path::new("/checkout");
    let cases = [
        (
            "crates/rimz/tests/integration/resume.rs",
            None,
            "integration::resume::x",
            "crates::rimz::tests::integration::resume::x",
        ),
        (
            "crates/rimz/tests/integration/main.rs",
            None,
            "integration::x",
            "crates::rimz::tests::integration::x",
        ),
        (
            "crates/rimz/tests/integration/examples/pi_extension.rs",
            None,
            "integration::examples::pi_extension::x",
            "crates::rimz::tests::integration::examples::pi_extension::x",
        ),
        ("tests/a.rs", None, "a::x", "tests::a::x"),
        (
            "crates/rimz/benches/hotpath/host.rs",
            None,
            "hotpath::host::x",
            "crates::rimz::benches::hotpath::host::x",
        ),
        (
            "crates/rimz/examples/seed_perf_workspace.rs",
            None,
            "seed_perf_workspace::x",
            "crates::rimz::examples::seed_perf_workspace::x",
        ),
        (
            "crates/rimz/tests/fixtures/zellij-trace/main.rs",
            None,
            "fixtures::zellij-trace::x",
            "crates::rimz::tests::fixtures::zellij-trace::x",
        ),
        (
            "crates/rimz/build.rs",
            None,
            "crates::rimz::build::x",
            "crates::rimz::build::x",
        ),
        (
            "crates/rimz/src/lsp/query/tests.rs",
            None,
            "lsp::query::tests::x",
            "lsp::query::tests::x",
        ),
        ("tests/fixtures/demo/src/lib.rs", None, "x", "x"),
        (
            "crates/rimz/src/nested/src/item.rs",
            None,
            "nested::item::x",
            "nested::item::x",
        ),
        (
            "tests/test_x.py",
            None,
            "tests::test_x::x",
            "tests::test_x::x",
        ),
        (
            "crates/rimz/tests/integration/resume.rs",
            Some("agent_ref"),
            "integration::resume::agent_ref::x",
            "crates::rimz::tests::integration::resume::agent_ref::x",
        ),
        ("tests.rs", None, "tests::x", "tests::x"),
        ("tests/main.rs", None, "x", "tests::x"),
    ];
    let mut actual = Vec::new();
    for (file, container, expected, previous) in cases {
        let indexed = json!([{
            "name": "x", "kind": 12, "containerName": container,
            "location": {"uri": format!("file:///checkout/{file}"), "range": range()}
        }]);
        let symbol: SymbolInformation = serde_json::from_value(indexed[0].clone()).unwrap();
        let printed = Candidate::new(root, &symbol).unwrap().name;
        for name in [printed.as_str(), expected, previous] {
            assert!(
                matches!(
                    resolve_symbol(root, name, indexed.clone()).unwrap(),
                    SymbolResolution::Unique(found) if found.location == symbol.location
                ),
                "{file}: {name} must resolve to the indexed item"
            );
        }
        actual.push(printed);
    }
    assert_eq!(actual, cases.map(|(_, _, expected, _)| expected));
}

#[test]
fn rust_target_candidates_list_reusable_names_in_text_and_json() {
    let root = Path::new("/checkout");
    let indexed = json!([
        {
            "name": "x", "kind": 12, "containerName": "agent_ref",
            "location": {
                "uri": "file:///checkout/crates/rimz/tests/integration/resume.rs", "range": range()
            }
        },
        {
            "name": "x", "kind": 12,
            "location": {"uri": "file:///checkout/src/other.rs", "range": range()}
        }
    ]);
    let symbols: Vec<SymbolInformation> = serde_json::from_value(indexed.clone()).unwrap();
    for output in [
        Output::NotFound {
            listed_symbols: 0,
            unresolved: 0,
            name: "wrong::x".into(),
            symbols: symbols.clone(),
        },
        Output::Ambiguous {
            unresolved: 0,
            name: "x".into(),
            symbols: symbols.clone(),
        },
    ] {
        let text = render_outcome(root, &output, false).unwrap();
        assert_eq!(
            text.lines().skip(1).collect::<Vec<_>>(),
            [
                "function integration::resume::agent_ref::x  crates/rimz/tests/integration/resume.rs:2:3",
                "function other::x  src/other.rs:2:3",
            ]
        );
        let json = outcome_json(root, &output).unwrap();
        assert_eq!(
            json["candidates"],
            json!([
                {
                    "name": "integration::resume::agent_ref::x", "kind": "function",
                    "position": "crates/rimz/tests/integration/resume.rs:2:3",
                    "target": "crates/rimz/tests/integration/resume.rs:2:3"
                },
                {
                    "name": "other::x", "kind": "function", "position": "src/other.rs:2:3",
                    "target": "src/other.rs:2:3"
                }
            ])
        );
        for (candidate, symbol) in json["candidates"].as_array().unwrap().iter().zip(&symbols) {
            assert!(matches!(
                resolve_symbol(root, candidate["name"].as_str().unwrap(), indexed.clone()).unwrap(),
                SymbolResolution::Unique(found) if found.location == symbol.location
            ));
        }
    }
}

#[test]
fn lookup_outcomes_render_qualified_reusable_candidates() {
    let root = Path::new("/checkout");
    let missing = Output::NotFound {
        listed_symbols: 0,
        unresolved: 0,
        name: "nosuch".into(),
        symbols: vec![],
    };
    assert_eq!(
        render_outcome(root, &missing, false).unwrap(),
        "not found: nosuch; search with find nosuch and rerun with a name or position it lists\n"
    );
    let symbols: Vec<SymbolInformation> = serde_json::from_value(json!([
        {"name": "read", "kind": 12, "location": {"uri": "file:///checkout/src/harness/launch_env.rs", "range": range()}},
        {"name": "read", "kind": 12, "containerName": "Container<'a>", "location": {"uri": "file:///outside/lib.rs", "range": range()}}
    ])).unwrap();
    let missing = Output::NotFound {
        listed_symbols: 0,
        unresolved: 0,
        name: "launch_git::read".into(),
        symbols: symbols.clone(),
    };
    insta::assert_snapshot!(render_outcome(root, &missing, false).unwrap(), @"
    not found: launch_git::read; 2 other symbols named read; rerun with one of these names or a position
    function Container::read  /outside/lib.rs:2:3
    function harness::launch_env::read  src/harness/launch_env.rs:2:3
    ");
    let json: Value = serde_json::from_str(&render_outcome(root, &missing, true).unwrap()).unwrap();
    assert_eq!(json["outcome"], "not-found");
    assert_eq!(
        json["candidates"][0],
        json!({
            "name": "Container::read", "kind": "function", "position": "/outside/lib.rs:2:3",
            "target": "/outside/lib.rs:2:3"
        })
    );
    for candidate in json["candidates"].as_array().unwrap() {
        assert!(matches!(
            resolve_symbol(
                root,
                candidate["name"].as_str().unwrap(),
                serde_json::to_value(&symbols).unwrap()
            )
            .unwrap(),
            SymbolResolution::Unique(_)
        ));
    }
    for output in [
        Output::NotFound {
            listed_symbols: 0,
            unresolved: 0,
            name: "wrong::read".into(),
            symbols: vec![symbols[0].clone(); 21],
        },
        Output::Ambiguous {
            unresolved: 0,
            name: "read".into(),
            symbols: vec![symbols[0].clone(); 21],
        },
    ] {
        let text = render_outcome(root, &output, false).unwrap();
        assert_eq!(text.lines().count(), 22);
        assert!(text.ends_with("1 more; narrow with a qualifier or use find\n"));
        let json: Value =
            serde_json::from_str(&render_outcome(root, &output, true).unwrap()).unwrap();
        assert_eq!(json["candidates"].as_array().unwrap().len(), 21);
    }
}

#[test]
fn find_ranks_exact_prefix_contains_then_other() {
    let symbols = json!(["unrelated", "rework", "worker", "work"].map(|name| json!({"name": name, "kind": 12, "location": {"uri": "file:///checkout/lib.rs", "range": range()}})));
    let root = Path::new("/checkout");
    let result = rank_find(root, "WORK", symbols).unwrap();
    assert_eq!(
        result
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["work", "worker", "rework", "unrelated"]
    );
    assert_eq!(
        render(
            Surface::Cli,
            Verb::Find,
            root,
            None,
            result,
            ListOptions::default(),
            &BTreeSet::new(),
            |_| Ok(json!([]))
        )
        .unwrap(),
        "function work  lib.rs:2:3\nfunction worker  lib.rs:2:3\nfunction rework  lib.rs:2:3\nfunction unrelated  lib.rs:2:3\n"
    );
}

#[test]
fn missing_qualifiers_preserve_exact_candidates_without_guessing() {
    for (written, name, file) in [
        ("launch_git::read", "read", "harness/launch_env.rs"),
        ("Store::open", "open", "store/mod.rs"),
        ("query::tests::foo", "foo", "lsp/query.rs"),
    ] {
        let symbol = json!({"name": name, "kind": 12, "location": {"uri": format!("file:///checkout/src/{file}"), "range": range()}});
        let SymbolResolution::Missing { candidates } = resolve_symbol(
            Path::new("/checkout"),
            written,
            json!([symbol.clone(), symbol]),
        )
        .unwrap() else {
            panic!("must not guess {written}")
        };
        assert_eq!(candidates.len(), 2, "{written}");
    }
    assert!(
        matches!(resolve_symbol(Path::new("/checkout"), "nosuch", json!([])).unwrap(), SymbolResolution::Missing { candidates } if candidates.is_empty())
    );
}

#[test]
fn not_found_candidates_collapse_re_exports_to_their_definition() {
    let symbols: Vec<SymbolInformation> = serde_json::from_value(json!([
        {"name": "Store", "kind": 23, "location": {"uri": "file:///checkout/src/lib.rs", "range": range()}},
        {"name": "Store", "kind": 23, "location": {"uri": "file:///checkout/src/store/mod.rs", "range": range()}}
    ]))
    .unwrap();
    let definition = symbols[1].location.clone();
    let definitions = vec![vec![definition]; symbols.len()];
    let symbols = collapse_symbols(symbols, definitions).into_symbols();
    let missing = Output::NotFound {
        listed_symbols: 0,
        unresolved: 0,
        name: "wrong::Store".into(),
        symbols,
    };
    insta::assert_snapshot!(render_outcome(Path::new("/checkout"), &missing, false).unwrap(), @"
    not found: wrong::Store; 1 other symbol named Store; rerun with one of these names or a position
    struct store::Store  src/store/mod.rs:2:3
    ");
}

fn broad_candidates(count: usize) -> Vec<SymbolInformation> {
    serde_json::from_value(json!(
        (0..count)
            .rev()
            .map(|n| json!({
                "name": "new", "kind": 12,
                "location": {"uri": format!("file:///checkout/src/c{n:02}.rs"), "range": range()}
            }))
            .collect::<Vec<_>>()
    ))
    .unwrap()
}

#[test]
fn collapse_resolves_only_the_ranked_head_and_collapses_its_aliases() {
    let mut requested = Vec::new();
    let (resolution, unresolved) = collapse_ranked(
        Path::new("/checkout"),
        "c44::new",
        broad_candidates(45),
        |symbols| {
            requested = symbols
                .iter()
                .map(|symbol| symbol.location.uri.clone())
                .collect();
            Ok(symbols
                .iter()
                .map(|symbol| {
                    let mut location = symbol.location.clone();
                    location.uri = location.uri.replace("c00.rs", "c01.rs");
                    vec![location]
                })
                .collect())
        },
    )
    .unwrap();
    let expected: Vec<_> = std::iter::once(44)
        .chain(0..29)
        .map(|n| format!("file:///checkout/src/c{n:02}.rs"))
        .collect();
    assert_eq!(
        requested, expected,
        "only the ranked top 30 get definition requests"
    );
    assert_eq!(unresolved, 15);
    let SymbolResolution::Ambiguous(symbols) = resolution else {
        panic!("unresolved candidates stay ambiguous")
    };
    assert_eq!(symbols.len(), 29);
    assert!(
        !symbols
            .iter()
            .any(|symbol| symbol.location.uri.ends_with("c00.rs"))
    );
    let output = Output::Ambiguous {
        name: "c44::new".into(),
        symbols,
        unresolved,
    };
    let json: Value =
        serde_json::from_str(&render_outcome(Path::new("/checkout"), &output, true).unwrap())
            .unwrap();
    assert_eq!(json["total"], 44);
    assert_eq!(json["truncated"], true);
    assert_eq!(json["candidates"].as_array().unwrap().len(), 29);
}

#[test]
fn complete_collapse_can_be_unique_but_an_unresolved_tail_cannot() {
    for count in [25, 45] {
        let mut requests = 0;
        let definition = broad_candidates(1).remove(0).location;
        let (resolution, unresolved) = collapse_ranked(
            Path::new("/checkout"),
            "new",
            broad_candidates(count),
            |symbols| {
                requests = symbols.len();
                Ok(vec![vec![definition.clone()]; symbols.len()])
            },
        )
        .unwrap();
        assert_eq!(requests, count.min(30));
        if count == 25 {
            assert_eq!(unresolved, 0);
            assert!(
                matches!(resolution, SymbolResolution::Unique(symbol) if symbol.location == definition)
            );
        } else {
            assert_eq!(unresolved, 15);
            assert!(
                matches!(resolution, SymbolResolution::Ambiguous(symbols) if symbols.len() == 1)
            );
        }
    }
}

#[test]
fn ranked_requests_keep_the_original_alias_representative() {
    let symbols = broad_candidates(3);
    let definition = broad_candidates(4).remove(0).location;
    let (resolution, unresolved) =
        collapse_ranked(Path::new("/checkout"), "new", symbols, |symbols| {
            Ok(symbols
                .iter()
                .map(|symbol| {
                    vec![if symbol.location.uri.ends_with("c00.rs") {
                        symbol.location.clone()
                    } else {
                        definition.clone()
                    }]
                })
                .collect())
        })
        .unwrap();
    assert_eq!(unresolved, 0);
    let SymbolResolution::Ambiguous(symbols) = resolution else {
        panic!("two definitions")
    };
    assert!(
        symbols
            .iter()
            .any(|symbol| symbol.location.uri.ends_with("c02.rs")),
        "keep the first indexed alias, not the first ranked alias"
    );
    assert!(
        !symbols
            .iter()
            .any(|symbol| symbol.location.uri.ends_with("c01.rs"))
    );
}

#[test]
fn collapsed_listed_candidates_keep_indexed_reexport_location() {
    let def_location = serde_json::from_value::<Location>(
        json!({"uri": "file:///checkout/src/def.rs", "range": range()}),
    )
    .unwrap();
    let reexport = SymbolInformation {
        name: "Foo".into(),
        kind: 12,
        location: serde_json::from_value::<Location>(
            json!({"uri": "file:///checkout/src/reexport.rs", "range": range()}),
        )
        .unwrap(),
        container_name: None,
    };
    let (not_found, unresolved) = collapse_candidates(
        Path::new("/checkout"),
        "wrong::Foo",
        vec![reexport.clone()],
        |_| Ok(vec![vec![def_location.clone()]]),
    )
    .unwrap();
    assert_eq!(unresolved, 0);
    assert_eq!(not_found.len(), 1);
    assert_eq!(not_found[0].location, reexport.location);

    let (resolution, unresolved) = collapse_ranked(
        Path::new("/checkout"),
        "new",
        broad_candidates(31),
        |symbols| Ok(vec![vec![def_location.clone()]; symbols.len()]),
    )
    .unwrap();
    assert_eq!(unresolved, 1);
    let SymbolResolution::Ambiguous(symbols) = resolution else {
        panic!("unresolved tail stays ambiguous");
    };
    assert_eq!(symbols.len(), 1);
    assert_ne!(symbols[0].location, def_location);
}

#[test]
fn unresolved_candidate_counts_are_explicit_even_when_the_head_collapses() {
    let root = Path::new("/checkout");
    for output in [
        Output::NotFound {
            listed_symbols: 0,
            name: "Wrong::new".into(),
            symbols: broad_candidates(1),
            unresolved: 15,
        },
        Output::Ambiguous {
            name: "new".into(),
            symbols: broad_candidates(1),
            unresolved: 15,
        },
    ] {
        let text = render_outcome(root, &output, false).unwrap();
        assert!(text.contains("up to 16"), "{text}");
        assert!(text.ends_with("15 more; narrow with a qualifier or use find\n"));
        let json: Value =
            serde_json::from_str(&render_outcome(root, &output, true).unwrap()).unwrap();
        assert_eq!(json["total"], 16);
        assert_eq!(json["truncated"], true);
    }
}

#[test]
fn aliases_collapse_to_definitions_without_guessing() {
    let location = |file: &str| {
        serde_json::from_value::<Location>(
            json!({"uri": format!("file:///checkout/{file}.rs"), "range": range()}),
        )
        .unwrap()
    };
    let symbols = || {
        ["alias", "original"]
            .map(|file| SymbolInformation {
                name: "work".into(),
                kind: 12,
                location: location(file),
                container_name: None,
            })
            .to_vec()
    };
    let resolved = collapse_symbols(symbols(), vec![vec![location("definition")]; 2]);
    assert!(
        matches!(resolved, SymbolResolution::Unique(found) if found.location == location("definition"))
    );
    for unresolved in [vec![], vec![location("one"), location("two")]] {
        let resolved = collapse_symbols(
            symbols(),
            vec![unresolved.clone(), vec![location("definition")]],
        );
        let SymbolResolution::Ambiguous(symbols) = resolved else {
            panic!("distinct definitions");
        };
        insta::allow_duplicates! {
            insta::assert_snapshot!(render_ambiguous(Path::new("/checkout"), "work", &symbols).unwrap(), @"
            ambiguous: 2 symbols named work; rerun with one of these names or a position
            function alias::work  alias.rs:2:3
            function original::work  original.rs:2:3
            ");
        }
    }
}

#[test]
fn incomplete_position_requires_a_column() {
    assert_eq!(
        Target::parse(Verb::Def, "src/lib.rs:12")
            .unwrap_err()
            .to_string(),
        "src/lib.rs:12 has no column; use path:line:col with 1-based line and column, or path:line:name"
    );
}

#[test]
fn missing_column_names_only_an_items_selection_line() {
    let range = json!({"start":{"line":0,"character":0},"end":{"line":20,"character":1}});
    let selection = json!({"start":{"line":11,"character":9},"end":{"line":11,"character":15}});
    let outline = json!([{"name":"outer","kind":2,"range":range,"selectionRange":range,"children":[{"name":"Entry","kind":10,"range":range,"selectionRange":selection}]}]);
    assert_eq!(
        missing_column(
            Path::new("/checkout"),
            Path::new("src/lib.rs"),
            12,
            Some(outline.clone())
        )
        .to_string(),
        "src/lib.rs:12 has no column; line 12 names enum Entry at src/lib.rs:12:10"
    );
    for outline in [None, Some(Value::Null), Some(json!([])), Some(outline)] {
        assert_eq!(
            missing_column(Path::new("/checkout"), Path::new("src/lib.rs"), 10, outline)
                .to_string(),
            "src/lib.rs:10 has no column; use path:line:col with 1-based line and column, or path:line:name"
        );
    }
}

#[test]
fn missing_column_understands_flat_outlines() {
    let outline = json!([{"name":"Entry","kind":23,"location":{"uri":"file:///checkout/src/lib.rs","range":{"start":{"line":11,"character":9},"end":{"line":11,"character":15}}}}]);
    assert_eq!(
        missing_column(
            Path::new("/checkout"),
            Path::new("src/lib.rs"),
            12,
            Some(outline)
        )
        .to_string(),
        "src/lib.rs:12 has no column; line 12 names struct Entry at src/lib.rs:12:10"
    );
}

#[test]
fn hover_text_trims_leading_blank_lines() {
    for (text, expected) in [
        (
            "\n\n```rust\nfn work()\n```  \n",
            "```rust\nfn work()\n```\n",
        ),
        ("\n\n    first\n    second\n", "    first\n    second\n"),
        (
            "\n \t\r\n    first\r\n    second \n",
            "    first\r\n    second\n",
        ),
    ] {
        let result = json!({"contents":{"kind":"markdown","value":text}});
        assert_eq!(
            render(
                Surface::Cli,
                Verb::Hover,
                Path::new("/checkout"),
                None,
                result,
                ListOptions::default(),
                &BTreeSet::new(),
                |_| panic!("hover needs no outline")
            )
            .unwrap(),
            expected
        );
    }
}

#[test]
fn uncovered_extension_is_a_target_failure() {
    let config = serde_json::from_value(
        json!({"command":["stub"],"extensions":["rs","rlib"],"root-markers":[]}),
    )
    .unwrap();
    let error = select(
        Path::new("/checkout"),
        &[],
        &BTreeMap::from([("rust".into(), config)]),
        None,
        Some(Path::new("README.md")),
        Some(Surface::Cli),
    )
    .unwrap_err();
    assert_eq!(error.exit_code(), 1);
    assert_eq!(
        error.to_string(),
        "no language server handles .md files (rust covers .rs, .rlib); use grep for this target"
    );
    let error = select(
        Path::new("/checkout"),
        &[],
        &BTreeMap::new(),
        None,
        Some(Path::new("README.md")),
        Some(Surface::Cli),
    )
    .unwrap_err();
    assert_eq!(error.exit_code(), 3);
}

#[test]
fn multiple_servers_name_the_root_without_configuration_prefix() {
    let entries = ["rust", "other"].map(|server| {
        serde_json::from_value(json!({
            "root":"/checkout", "server":server, "nonce":"test", "broker_pid":1,
            "broker_start_token":"test", "state":"ready", "started_at_ms":0,
            "estimate_bytes":0, "settings_hash":"", "request_count":0, "peak_rss_kb":0, "leases":[]
        }))
        .unwrap()
    });
    let error = select(
        Path::new("/checkout"),
        &entries,
        &BTreeMap::new(),
        None,
        None,
        Some(Surface::Cli),
    )
    .unwrap_err();
    assert_eq!(error.exit_code(), 1);
    assert_eq!(
        error.to_string(),
        "multiple language servers for /checkout: other, rust; choose --server NAME"
    );
}

#[test]
fn collapsed_candidates_keep_names_accepted_by_workspace_search() {
    let root = Path::new("/checkout");
    let indexed = json!(["alias", "other"].map(|file| json!({"name": "work", "kind": 12, "location": {"uri": format!("file:///checkout/src/{file}.rs"), "range": range()}})));
    let symbols: Vec<SymbolInformation> = serde_json::from_value(indexed.clone()).unwrap();
    let definitions = symbols
        .iter()
        .map(|symbol| {
            let mut resolved = symbol.location.clone();
            if resolved.uri.ends_with("/alias.rs") {
                resolved.uri = "file:///checkout/src/definition.rs".into();
            }
            vec![resolved]
        })
        .collect();
    let SymbolResolution::Ambiguous(symbols) = collapse_symbols(symbols, definitions) else {
        panic!("two distinct definitions")
    };
    for symbol in symbols {
        let candidate = Candidate::new(root, &symbol).unwrap();
        assert!(
            matches!(
                resolve_symbol(root, &candidate.name, indexed.clone()).unwrap(),
                SymbolResolution::Unique(_)
            ),
            "{} is not an indexed name",
            candidate.name
        );
    }
}

fn list_item(verb: Verb, uri: &str, line: u32) -> Value {
    let range = json!({"start":{"line":line,"character":0},"end":{"line":line,"character":1}});
    let location = json!({"uri":uri,"range":range});
    let call = json!({"name":"work","kind":12,"uri":uri,"range":range,"selectionRange":range});
    match verb {
        Verb::Refs | Verb::Impl => location,
        Verb::Find => json!({"name":"work","kind":12,"location":location}),
        Verb::Callers => json!({"from":call}),
        Verb::Callees => json!({"to":call}),
        _ => unreachable!(),
    }
}

fn inline_tests() -> Value {
    json!([{"name":"tests","kind":2,"range":{"start":{"line":0,"character":0},"end":{"line":2,"character":0}},"selectionRange":range()}])
}

fn assert_test_last_groups(verb: Verb, noun: &str) {
    let items: Vec<_> = [
        ("file:///external/tests/a.rs", 0),
        ("file:///checkout/z.rs", 2),
        ("file:///external/a.rs", 0),
        ("file:///checkout/a.rs", 0),
        ("file:///checkout/tests/a.rs", 0),
        ("file:///checkout/a.rs", 2),
        ("file:///external/a.rs", 2),
    ]
    .into_iter()
    .map(|(uri, line)| list_item(verb, uri, line))
    .collect();
    let suffix = if verb == Verb::Refs { "source" } else { "work" };
    let production =
        format!("a.rs\n  3:1  {suffix}\nz.rs\n  3:1  {suffix}\n/external/a.rs\n  3:1  {suffix}\n");
    for limit in [None, NonZeroUsize::new(4)] {
        let mut outlines = Vec::new();
        let rendered = render_with_source(
            Surface::Cli,
            verb,
            Path::new("/checkout"),
            None,
            json!(items),
            ListOptions {
                external: true,
                limit,
                no_tests: false,
            },
            &BTreeSet::new(),
            |_, _| Ok("source".into()),
            |uri| {
                outlines.push(uri.to_owned());
                Ok(inline_tests())
            },
        )
        .unwrap();
        let expected = if limit.is_some() {
            format!(
                "7 {noun}, 4 in tests (showing 4, tests last)\n{production}tests:\na.rs\n  1:1  {suffix}\n3 more; add --limit N or --all\n"
            )
        } else {
            format!(
                "{production}tests:\na.rs\n  1:1  {suffix}\ntests/a.rs\n  1:1  {suffix}\n/external/a.rs\n  1:1  {suffix}\n/external/tests/a.rs\n  1:1  {suffix}\n"
            )
        };
        assert_eq!(rendered, expected);
        assert_eq!(
            outlines,
            [
                "file:///checkout/a.rs",
                "file:///checkout/z.rs",
                "file:///external/a.rs"
            ]
        );
    }
}

#[test]
fn refs_put_production_before_inline_and_path_tests() {
    assert_test_last_groups(Verb::Refs, "references");
}

#[test]
fn callers_put_production_before_inline_and_path_tests() {
    assert_test_last_groups(Verb::Callers, "callers");
}

#[test]
fn callers_keep_distinct_names_at_one_position_and_refs_deduplicate_locations() {
    let root = Path::new("/checkout");
    let uri = "file:///checkout/a.rs";
    let start = json!({"line": 1, "character": 2});
    let first = json!({"start": start, "end": {"line": 1, "character": 4}});
    let second = json!({"start": start, "end": {"line": 1, "character": 6}});
    let call = |name| {
        json!({
            "from": {
                "name": name,
                "kind": 12,
                "uri": uri,
                "range": first,
                "selectionRange": first,
            }
        })
    };
    let callers = render_with_source(
        Surface::Cli,
        Verb::Callers,
        root,
        None,
        json!([call("beta"), call("alpha")]),
        ListOptions::default(),
        &BTreeSet::new(),
        |_, _| Ok("source".into()),
        |_| Ok(json!(null)),
    )
    .unwrap();
    assert_eq!(callers, "a.rs\n  2:3  alpha\n  2:3  beta\n");

    let refs = render_with_source(
        Surface::Cli,
        Verb::Refs,
        root,
        None,
        json!([
            {"uri": uri, "range": first},
            {"uri": uri, "range": second},
        ]),
        ListOptions::default(),
        &BTreeSet::new(),
        |_, _| Ok("source".into()),
        |_| Ok(json!(null)),
    )
    .unwrap();
    assert_eq!(refs, "a.rs\n  2:3  source\n");
}

#[test]
fn find_names_reuse_outlines_per_symbol_and_remain_reusable() {
    let root = Path::new("/checkout");
    let node = |name, kind, start, end, children| {
        json!({"name":name,"kind":kind,
            "range":{"start":{"line":start,"character":0},"end":{"line":end,"character":0}},
            "selectionRange":{
                "start":{"line":start,"character":0},"end":{"line":start,"character":4}
            },
            "children":children})
    };
    let outline = json!([
        node("load", 12, 1, 2, json!([])),
        node(
            "tests",
            2,
            2,
            7,
            json!([
                node("load", 12, 3, 4, json!([])),
                node(
                    "impl RunFixture<T>",
                    5,
                    4,
                    7,
                    json!([node("open", 12, 5, 6, json!([]))])
                )
            ])
        ),
        node(
            "impl Store<T>",
            5,
            8,
            11,
            json!([node("open", 12, 9, 10, json!([]))])
        )
    ]);
    let symbols = vec![
        twin("load", "a", None, 1),
        twin("load", "a", None, 3),
        twin("open", "a", Some("RunFixture"), 5),
        twin("open", "a", Some("Store"), 9),
        twin("missing", "a", Some("Server"), 99),
    ];
    let mut requests = Vec::new();
    let rendered = render(
        Surface::Cli,
        Verb::Find,
        root,
        None,
        serde_json::to_value(&symbols).unwrap(),
        ListOptions {
            limit: None,
            ..ListOptions::default()
        },
        &BTreeSet::new(),
        |path| {
            requests.push(path.to_owned());
            Ok(outline.clone())
        },
    )
    .unwrap();
    assert_eq!(requests, [Path::new("/checkout/src/a.rs")]);
    assert_eq!(
        rendered,
        "function a::load  src/a.rs:2:1\nfunction a::Store::open  src/a.rs:10:1\nfunction a::Server::missing  src/a.rs:100:1\ntests:\nfunction a::tests::load  src/a.rs:4:1\nfunction a::tests::RunFixture::open  src/a.rs:6:1\n"
    );
    let outlines = BTreeMap::from([(
        "file:///checkout/src/a.rs".into(),
        serde_json::from_value(outline).unwrap(),
    )]);
    for line in rendered
        .lines()
        .filter_map(|line| line.strip_prefix("function "))
    {
        let (name, position) = line.split_once("  ").unwrap();
        let member = name.rsplit("::").next().unwrap();
        let candidates: Vec<_> = symbols
            .iter()
            .filter(|symbol| symbol.name == member)
            .cloned()
            .collect();
        let resolved = if member == "missing" {
            match_symbols(root, name, candidates).unwrap()
        } else {
            rematch_enriched(root, name, &candidates, &outlines)
                .unwrap()
                .unwrap()
        };
        let SymbolResolution::Unique(symbol) = resolved else {
            panic!("{name} must resolve to its own item");
        };
        assert_eq!(
            position_text(root, &symbol.location.uri, symbol.location.range.start).unwrap(),
            position
        );
    }
}

#[test]
fn find_skips_extern_blocks_and_keeps_complete_self_types() {
    let node = |name, kind, start, end, children| {
        json!({"name":name,"kind":kind,
            "range":{"start":{"line":start,"character":0},"end":{"line":end,"character":0}},
            "selectionRange":{
                "start":{"line":start,"character":0},"end":{"line":start,"character":4}
            },"children":children})
    };
    let outline = json!([
        node(
            "extern \"C\"",
            3,
            0,
            3,
            json!([node("getpid", 12, 1, 2, json!([]))])
        ),
        node(
            "tests",
            2,
            3,
            8,
            json!([
                node(
                    "extern",
                    3,
                    4,
                    6,
                    json!([node("getpid", 12, 5, 6, json!([]))])
                ),
                node(
                    "impl Trait for (Tuple, u8)",
                    19,
                    6,
                    8,
                    json!([node("method", 12, 7, 8, json!([]))])
                )
            ])
        ),
        node(
            "impl Trait for (Tuple, u8)",
            19,
            8,
            11,
            json!([node("method", 12, 9, 10, json!([]))])
        ),
        node(
            "impl dyn Trait + Send",
            19,
            11,
            14,
            json!([node("method", 12, 12, 13, json!([]))])
        ),
        node(
            "impl Trait for fn(u8) -> Out",
            19,
            14,
            17,
            json!([node("call", 12, 15, 16, json!([]))])
        )
    ]);
    let mut requests = 0;
    let rendered = render(
        Surface::Cli,
        Verb::Find,
        Path::new("/checkout"),
        None,
        json!([
            twin("getpid", "ffi", None, 1),
            twin("getpid", "ffi", None, 5),
            twin("method", "ffi", Some("(Tuple, u8)"), 9),
            twin("method", "ffi", Some("(Tuple, u8)"), 7),
            twin("method", "ffi", Some("dyn Trait + Send"), 12),
            twin("call", "ffi", Some("fn(u8) -> Out"), 15)
        ]),
        ListOptions {
            limit: None,
            ..ListOptions::default()
        },
        &BTreeSet::new(),
        |_| {
            requests += 1;
            Ok(outline.clone())
        },
    )
    .unwrap();
    assert_eq!(requests, 1);
    assert_eq!(
        rendered,
        concat!(
            "function ffi::getpid  src/ffi.rs:2:1\n",
            "function ffi::(Tuple, u8)::method  src/ffi.rs:10:1\n",
            "function ffi::dyn Trait + Send::method  src/ffi.rs:13:1\n",
            "function ffi::fn(u8) -> Out::call  src/ffi.rs:16:1\n",
            "tests:\n",
            "function ffi::tests::getpid  src/ffi.rs:6:1\n",
            "function ffi::tests::(Tuple, u8)::method  src/ffi.rs:8:1\n"
        )
    );
}

#[test]
fn find_keeps_names_from_outlines_read_before_a_failure() {
    let Symbols::Tree(nodes) = twin_outline() else {
        panic!("hierarchical fixture");
    };
    let outline = serde_json::to_value(nodes).unwrap();
    for failed in [None, Some(json!({"invalid":"outline"}))] {
        let mut requests = Vec::new();
        let rendered = render(
            Surface::Cli,
            Verb::Find,
            Path::new("/checkout"),
            None,
            json!([
                twin("load", "a", None, 3),
                twin("load", "b", Some("Server"), 3),
                twin("load", "c", Some("Later"), 3),
            ]),
            ListOptions {
                limit: None,
                ..ListOptions::default()
            },
            &BTreeSet::new(),
            |path| {
                requests.push(path.to_owned());
                if path == Path::new("/checkout/src/a.rs") {
                    return Ok(outline.clone());
                }
                failed
                    .clone()
                    .ok_or_else(|| LspErr::Protocol("outline unavailable".into()))
            },
        )
        .unwrap();
        assert_eq!(
            requests,
            [
                Path::new("/checkout/src/a.rs"),
                Path::new("/checkout/src/b.rs")
            ]
        );
        assert_eq!(
            rendered,
            "function a::tests::load  src/a.rs:4:1\nfunction b::Server::load  src/b.rs:4:1\nfunction c::Later::load  src/c.rs:4:1\n"
        );
    }
}

#[test]
fn find_null_outlines_keep_classifying_later_files_and_counting_tests() {
    let mut requests = Vec::new();
    let rendered = render(
        Surface::Cli,
        Verb::Find,
        Path::new("/checkout"),
        None,
        json!(["a.rs", "b.rs", "c.rs", "tests/d.rs"].map(|path| list_item(
            Verb::Find,
            &format!("file:///checkout/{path}"),
            0
        ))),
        ListOptions {
            limit: NonZeroUsize::new(2),
            ..ListOptions::default()
        },
        &BTreeSet::new(),
        |path| {
            requests.push(path.to_owned());
            Ok(if path == Path::new("/checkout/b.rs") {
                Value::Null
            } else {
                inline_tests()
            })
        },
    )
    .unwrap();
    assert_eq!(
        requests,
        [
            Path::new("/checkout/a.rs"),
            Path::new("/checkout/b.rs"),
            Path::new("/checkout/c.rs")
        ]
    );
    assert_eq!(
        rendered,
        "4 symbols, 3 in tests (showing 2, tests last)\nfunction b::work  b.rs:1:1\ntests:\nfunction a::work  a.rs:1:1\n2 more; add --limit N or --all\n"
    );
}

#[test]
fn find_keeps_rank_within_production_and_tests() {
    let root = Path::new("/checkout");
    let symbol = |name, uri, line| {
        let mut symbol = list_item(Verb::Find, uri, line);
        symbol["name"] = json!(name);
        symbol
    };
    let ranked = rank_find(
        root,
        "work",
        json!([
            symbol("work", "file:///checkout/tests/a.rs", 0),
            symbol("worker", "file:///checkout/z.rs", 2),
            symbol("rework", "file:///checkout/a.rs", 0),
            symbol("unrelated", "file:///checkout/a.rs", 2),
            symbol("work", "file:///external/a.rs", 2),
            symbol("worker", "file:///external/tests/a.rs", 0),
        ]),
    )
    .unwrap();
    let mut outlines = Vec::new();
    let rendered = render(
        Surface::Cli,
        Verb::Find,
        root,
        None,
        ranked,
        ListOptions {
            external: true,
            limit: None,
            no_tests: false,
        },
        &BTreeSet::new(),
        |path| {
            outlines.push(path.to_owned());
            Ok(inline_tests())
        },
    )
    .unwrap();
    assert_eq!(
        rendered,
        "function z::worker  z.rs:3:1\nfunction a::unrelated  a.rs:3:1\nfunction work  /external/a.rs:3:1\ntests:\nfunction a::work  tests/a.rs:1:1\nfunction a::rework  a.rs:1:1\nfunction worker  /external/tests/a.rs:1:1\n"
    );
    assert_eq!(
        outlines,
        [
            Path::new("/checkout/z.rs"),
            Path::new("/checkout/a.rs"),
            Path::new("/external/a.rs")
        ]
    );
}

#[test]
fn capped_test_walk_stops_at_production_limit() {
    for (verb, noun) in [
        (Verb::Refs, "references"),
        (Verb::Callers, "callers"),
        (Verb::Find, "symbols"),
    ] {
        let items: Vec<_> = ["a.rs", "b_tests.rs", "c.rs", "d.rs"]
            .map(|path| list_item(verb, &format!("file:///checkout/{path}"), 0))
            .into();
        let mut outlines = Vec::new();
        let mut reads = Vec::new();
        let rendered = render_with_source(
            Surface::Cli,
            verb,
            Path::new("/checkout"),
            None,
            json!(items),
            ListOptions {
                limit: NonZeroUsize::new(1),
                ..ListOptions::default()
            },
            &BTreeSet::new(),
            |uri, line| {
                reads.push((uri.to_owned(), line));
                Ok("source".into())
            },
            |uri| {
                outlines.push(uri.to_owned());
                Ok(if uri.ends_with("/a.rs") {
                    inline_tests()
                } else {
                    json!([])
                })
            },
        )
        .unwrap();
        let entry = match verb {
            Verb::Refs => "c.rs\n  1:1  source\n",
            Verb::Callers => "c.rs\n  1:1  work\n",
            _ => "function c::work  c.rs:1:1\n",
        };
        assert_eq!(
            rendered,
            format!("4 {noun} (showing 1, tests last)\n{entry}3 more; add --limit N or --all\n")
        );
        assert_eq!(outlines, ["file:///checkout/a.rs", "file:///checkout/c.rs"]);
        assert_eq!(
            reads,
            if verb == Verb::Refs {
                vec![("file:///checkout/c.rs".into(), 0)]
            } else {
                vec![]
            }
        );
    }
}

fn assert_outline_fallback(no_tests: bool) {
    for verb in [Verb::Refs, Verb::Callers, Verb::Find] {
        if no_tests && verb == Verb::Find {
            continue;
        }
        for malformed in [false, true] {
            let mut outlines = Vec::new();
            let items: Vec<_> = [("a.rs", 0), ("a.rs", 1), ("other.rs", 0), ("tests/a.rs", 0)]
                .map(|(path, line)| list_item(verb, &format!("file:///checkout/{path}"), line))
                .into();
            let rendered = render_with_source(
                Surface::Cli,
                verb,
                Path::new("/checkout"),
                None,
                json!(items),
                ListOptions {
                    limit: None,
                    no_tests,
                    ..ListOptions::default()
                },
                &BTreeSet::new(),
                |_, _| Ok("source".into()),
                |uri| {
                    outlines.push(uri.to_owned());
                    if uri.ends_with("/other.rs") {
                        return Ok(inline_tests());
                    }
                    if malformed {
                        return Ok(json!({"invalid":"outline"}));
                    }
                    Err(LspErr::Protocol("outline unavailable".into()))
                },
            );
            assert!(
                rendered.is_ok(),
                "outline failures must keep path-classified results: {rendered:?}"
            );
            let rendered = rendered.unwrap();
            assert_eq!(outlines, ["file:///checkout/a.rs"]);
            if verb == Verb::Find {
                assert_eq!(
                    rendered.matches("function a::work  a.rs:").count(),
                    2,
                    "{rendered}"
                );
            } else {
                let suffix = if verb == Verb::Refs { "source" } else { "work" };
                assert!(
                    rendered.starts_with(&format!("a.rs\n  1:1  {suffix}\n  2:1  {suffix}\n")),
                    "{rendered}"
                );
            }
            if no_tests {
                let noun = if verb == Verb::Refs {
                    "references"
                } else {
                    "callers"
                };
                assert!(rendered.contains("other.rs"), "{rendered}");
                assert!(!rendered.contains("tests/a.rs"), "{rendered}");
                assert!(
                    rendered.ends_with(&format!(
                        "1 test {noun} hidden; drop --no-tests to show them\n"
                    )),
                    "{rendered}"
                );
            } else {
                assert_eq!(rendered.matches("tests:\n").count(), 1, "{rendered}");
            }
        }
    }
}

#[test]
fn test_last_outline_failure_falls_back_to_paths() {
    assert_outline_fallback(false);
}

#[test]
fn no_tests_outline_failure_falls_back_to_paths() {
    assert_outline_fallback(true);
}

#[test]
fn failed_test_outlines_disable_enrichment_and_counts() {
    for no_tests in [false, true] {
        let items =
            ["a.rs", "b.rs", "c.rs", "tests/a.rs"].map(|path| format!("file:///checkout/{path}"));
        let mut requests = 0;
        let partition = partition_tests(
            Path::new("/checkout"),
            items,
            ListOptions {
                limit: None,
                no_tests,
                ..ListOptions::default()
            },
            true,
            |uri| {
                (
                    uri,
                    Position {
                        line: 0,
                        character: 0,
                    },
                )
            },
            &mut |_| {
                requests += 1;
                Err(LspErr::Protocol("outline unavailable".into()))
            },
        )
        .unwrap();
        assert_eq!(requests, 1, "stop enrichment after the first outline error");
        assert_eq!(partition.tests, None, "module-test count is unknown");
        assert_eq!(partition.items.len(), if no_tests { 3 } else { 4 });
        assert_eq!(partition.hidden, no_tests.then_some(1), "path-rule tests");
        let header = finish_list(
            Surface::Cli,
            vec![],
            0,
            4,
            3,
            "references",
            partition.tests,
            partition.hidden,
        );
        assert!(!header.contains("in tests"), "{header}");
        assert_eq!(header.contains("tests last"), !no_tests, "{header}");
        assert_eq!(
            header.ends_with("1 test references hidden; drop --no-tests to show them\n"),
            no_tests,
            "{header}"
        );
    }
}

#[test]
fn test_only_lists_keep_counts_and_boundary() {
    for (verb, noun) in [
        (Verb::Refs, "references"),
        (Verb::Callers, "callers"),
        (Verb::Find, "symbols"),
    ] {
        let rendered = render_with_source(
            Surface::Cli,
            verb,
            Path::new("/checkout"),
            None,
            json!([
                list_item(verb, "file:///checkout/tests/a.rs", 0),
                list_item(verb, "file:///checkout/tests/a.rs", 1)
            ]),
            ListOptions {
                limit: NonZeroUsize::new(1),
                ..ListOptions::default()
            },
            &BTreeSet::new(),
            |_, _| Ok("source".into()),
            |_| panic!("test paths need no outline"),
        )
        .unwrap();
        let entry = match verb {
            Verb::Refs => "tests/a.rs\n  1:1  source\n",
            Verb::Callers => "tests/a.rs\n  1:1  work\n",
            _ => "function a::work  tests/a.rs:1:1\n",
        };
        assert_eq!(
            rendered,
            format!(
                "2 {noun}, 2 in tests (showing 1, tests last)\ntests:\n{entry}1 more; add --limit N or --all\n"
            )
        );
    }
}

#[test]
fn render_find_with_no_tests_counts_only_production_and_reports_hidden_tests() {
    let items = json!([
        list_item(Verb::Find, "file:///checkout/src/a.rs", 0),
        list_item(Verb::Find, "file:///checkout/src/b.rs", 1),
        list_item(Verb::Find, "file:///checkout/tests/c.rs", 2)
    ]);
    let truncated = render_with_source(
        Surface::Cli,
        Verb::Find,
        Path::new("/checkout"),
        None,
        items.clone(),
        ListOptions {
            external: false,
            limit: NonZeroUsize::new(1),
            no_tests: true,
        },
        &BTreeSet::new(),
        |_, _| Ok("source".into()),
        |_| Ok(json!([])),
    )
    .unwrap();
    assert_eq!(
        truncated,
        "2 symbols (showing 1)\nfunction a::work  src/a.rs:1:1\n1 more; add --limit N or --all\n1 test symbols hidden; drop --no-tests to show them\n"
    );

    let full = render_with_source(
        Surface::Cli,
        Verb::Find,
        Path::new("/checkout"),
        None,
        items,
        ListOptions {
            external: false,
            limit: NonZeroUsize::new(50),
            no_tests: true,
        },
        &BTreeSet::new(),
        |_, _| Ok("source".into()),
        |_| Ok(json!([])),
    )
    .unwrap();
    assert_eq!(
        full,
        "function a::work  src/a.rs:1:1\nfunction b::work  src/b.rs:2:1\n1 test symbols hidden; drop --no-tests to show them\n"
    );
}

#[test]
fn list_caps_count_locations_and_only_read_displayed_source() {
    for (verb, noun) in [
        (Verb::Refs, "references"),
        (Verb::Impl, "implementations"),
        (Verb::Callers, "callers"),
        (Verb::Callees, "callees"),
        (Verb::Find, "symbols"),
    ] {
        let item = |line, uri| list_item(verb, uri, line);
        let tests_last = matches!(verb, Verb::Refs | Verb::Callers | Verb::Find);
        let items: Vec<_> = std::iter::once(item(0, "file:///external/a.rs"))
            .chain((0..52).map(|line| item(line, "file:///checkout/z.rs")))
            .collect();
        for (limit, shown) in [
            (NonZeroUsize::new(50), 50),
            (NonZeroUsize::new(3), 3),
            (None, 52),
        ] {
            let mut reads = Vec::new();
            let mut outlines = Vec::new();
            let rendered = render_with_source(
                Surface::Cli,
                verb,
                Path::new("/checkout"),
                None,
                json!(items),
                ListOptions {
                    external: false,
                    limit,
                    no_tests: false,
                },
                &BTreeSet::new(),
                |uri, line| {
                    reads.push((uri.to_owned(), line));
                    Ok("source".into())
                },
                |uri| {
                    outlines.push(uri.to_owned());
                    Ok(json!([]))
                },
            )
            .unwrap();
            if shown < 52 {
                assert!(
                    rendered.starts_with(&format!(
                        "52 {noun} (showing {shown}{})\n",
                        if tests_last { ", tests last" } else { "" }
                    )),
                    "{rendered}"
                );
                assert!(rendered.ends_with(&format!("{} more; add --limit N or --all\n1 outside the checkout hidden; add --external to show them\n", 52 - shown)));
            } else {
                assert!(!rendered.contains("showing"));
                assert!(!rendered.contains("more;"));
            }
            assert_eq!(
                outlines,
                if tests_last {
                    vec!["file:///checkout/z.rs"]
                } else {
                    vec![]
                }
            );
            assert_eq!(
                rendered
                    .lines()
                    .filter(|line| line.starts_with("  ") || line.starts_with("function "))
                    .count(),
                shown
            );
            if matches!(verb, Verb::Refs | Verb::Impl) {
                assert_eq!(reads.len(), shown);
                assert!(
                    reads
                        .iter()
                        .all(|(uri, line)| uri == "file:///checkout/z.rs" && *line < shown as u32)
                );
            } else {
                assert!(reads.is_empty());
            }
        }
        let rendered = render(
            Surface::Cli,
            verb,
            Path::new("/checkout"),
            None,
            json!(items),
            ListOptions {
                external: true,
                ..ListOptions::default()
            },
            &BTreeSet::new(),
            |_| {
                assert!(tests_last);
                Ok(json!([]))
            },
        )
        .unwrap();
        assert!(rendered.starts_with(&format!(
            "53 {noun} (showing 50{})\n",
            if tests_last { ", tests last" } else { "" }
        )));
        assert!(!rendered.contains("/external/"));
        assert!(rendered.ends_with("3 more; add --limit N or --all\n"));
    }
}

#[test]
fn grouped_locations_trim_unicode_snippets_and_sort_positions() {
    let location = |uri, line| json!({"uri":uri,"range":{"start":{"line":line,"character":2},"end":{"line":line,"character":3}}});
    let text = format!("  {}é{}  ", "a".repeat(98), "z".repeat(51));
    let rendered = render_with_source(
        Surface::Cli,
        Verb::Refs,
        Path::new("/checkout"),
        None,
        json!([
            location("file:///outside/a.rs", 0),
            location("file:///checkout/z.rs", 3),
            location("file:///checkout/z.rs", 1)
        ]),
        ListOptions {
            external: true,
            ..ListOptions::default()
        },
        &BTreeSet::new(),
        |_, _| Ok(text.clone()),
        |_| Ok(json!([])),
    )
    .unwrap();
    let snippet = format!("{}é…", "a".repeat(98));
    assert_eq!(
        rendered,
        format!("z.rs\n  2:3  {snippet}\n  4:3  {snippet}\n/outside/a.rs\n  1:3  {snippet}\n")
    );
}

#[test]
fn verb_text_renderers() {
    let root = Path::new("/checkout");
    let uri = "file:///checkout/src/lib.rs";
    let location = json!({"uri": uri, "range": range()});
    let show = |verb, result| {
        render_with_source(
            Surface::Cli,
            verb,
            root,
            Some(uri),
            result,
            ListOptions::default(),
            &BTreeSet::new(),
            |_, _| Ok("  fn work() {}  ".into()),
            |_| {
                assert!(matches!(verb, Verb::Refs | Verb::Callers | Verb::Find));
                Ok(json!([]))
            },
        )
        .unwrap()
    };
    insta::assert_snapshot!(show(Verb::Def, location.clone()), @"src/lib.rs:2:3  fn work() {}");
    insta::assert_snapshot!(show(Verb::Refs, json!([location, location])), @"
    src/lib.rs
      2:3  fn work() {}
    ");
    insta::assert_snapshot!(show(Verb::Impl, json!([{"targetUri": uri, "targetSelectionRange": range()}])), @"
    src/lib.rs
      2:3  fn work() {}
    ");
    insta::assert_snapshot!(show(Verb::Hover, json!({"contents": [{"language": "rust", "value": "fn work()"}, "Does work."]})), @"
    ```rust
    fn work()
    ```

    Does work.
    ");
    let child = json!({"name": "work", "kind": 12, "range": range(), "selectionRange": range()});
    insta::assert_snapshot!(show(Verb::Symbols, json!([{"name": "Engine", "kind": 23, "range": range(), "selectionRange": range(), "children": [child]}])), @"
    struct Engine  src/lib.rs:2:3
      function work  src/lib.rs:2:3
    ");
    let symbol =
        json!({"name": "work", "kind": 12, "location": location, "containerName": "Engine"});
    insta::assert_snapshot!(show(Verb::Find, json!([symbol])), @"function Engine::work  src/lib.rs:2:3");
    let item = json!({"name": "work", "kind": 12, "uri": uri, "range": range(), "selectionRange": range()});
    insta::assert_snapshot!(show(Verb::Callers, json!([{"from": item}, {"from": item}])), @"
    src/lib.rs
      2:3  work
    ");
    insta::assert_snapshot!(show(Verb::Callees, json!([{"to": item}])), @"
    src/lib.rs
      2:3  work
    ");
    assert_eq!(show(Verb::Refs, json!([])), "no results\n");
    assert_eq!(
        show(
            Verb::Hover,
            json!({"contents": {"kind": "markdown", "value": "**work**"}})
        ),
        "**work**\n"
    );
    assert_eq!(
        show(Verb::Symbols, json!([symbol])),
        show(Verb::Find, json!([symbol]))
    );
}

fn at(line: u32, character: u32) -> Value {
    json!({"start": {"line": line, "character": character},
           "end": {"line": line, "character": character + 4}})
}

fn text_positions(text: &str) -> Vec<String> {
    let position = |token: &str| {
        let mut parts = token.rsplitn(3, ':');
        let numeric = |part: Option<&str>| {
            part.is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        };
        numeric(parts.next()) && numeric(parts.next()) && parts.next().is_some()
    };
    let mut header = String::new();
    let mut positions = Vec::new();
    for line in text.lines() {
        let first = line.split_whitespace().next().unwrap_or_default();
        if line.starts_with("  ") && position(&format!("x:{first}")) {
            positions.push(format!("{header}:{first}"));
        } else if let Some(token) = line.split_whitespace().find(|token| position(token)) {
            positions.push(token.to_owned());
        } else if line != "tests:" {
            header = line.to_owned();
        }
    }
    positions.sort();
    positions
}

fn json_target_values(value: &Value, targets: &mut Vec<String>) {
    match value {
        Value::Array(items) => items
            .iter()
            .for_each(|item| json_target_values(item, targets)),
        Value::Object(object) => {
            if let Some(Value::String(target)) = object.get("target") {
                targets.push(target.clone());
            }
            object
                .values()
                .for_each(|item| json_target_values(item, targets));
        }
        _ => {}
    }
}

fn without_targets(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(without_targets).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| *key != "target")
                .map(|(key, value)| (key.clone(), without_targets(value)))
                .collect(),
        ),
        value => value.clone(),
    }
}

#[test]
fn json_targets_equal_the_text_positions_and_strip_to_the_raw_answer() {
    let root = Path::new("/checkout");
    let uri = "file:///checkout/src/lib.rs";
    let other = "file:///other/lib.rs";
    let location = |uri: &str, line| json!({"uri": uri, "range": at(line, 4)});
    let link = |uri: &str, line| json!({"targetUri": uri, "targetRange": at(line - 1, 0), "targetSelectionRange": at(line, 7)});
    let symbol = |name: &str, uri: &str, line| json!({"name": name, "kind": 12, "location": location(uri, line)});
    let item = |name: &str, uri: &str, line| {
        json!({"name": name, "kind": 12, "uri": uri, "range": at(line - 1, 0),
               "selectionRange": at(line, 3)})
    };
    let calls = |key: &str| {
        json!([
            {key: item("first", uri, 3), "fromRanges": [at(30, 1)]},
            {key: item("second", other, 9), "fromRanges": [at(31, 2), at(32, 3)]}
        ])
    };
    let leaf = json!({"name": "inner", "kind": 13, "range": at(6, 0), "selectionRange": at(6, 8)});
    let child = json!({"name": "work", "kind": 12, "range": at(4, 0), "selectionRange": at(5, 7),
                       "children": [leaf]});
    let tree = json!([
        {"name": "Engine", "kind": 23, "range": at(1, 0), "selectionRange": at(2, 7),
         "children": [child]},
        {"name": "other", "kind": 12, "range": at(8, 0), "selectionRange": at(9, 3)}
    ]);
    let shapes = [
        (Verb::Def, location(uri, 2)),
        (Verb::Def, json!([location(uri, 2), location(other, 5)])),
        (Verb::Def, json!([link(uri, 2), link(other, 5)])),
        (
            Verb::Refs,
            json!([location(uri, 2), location(uri, 7), location(other, 5)]),
        ),
        (Verb::Impl, json!([location(uri, 2), link(other, 5)])),
        (
            Verb::Find,
            json!([symbol("work", uri, 2), symbol("work", other, 5)]),
        ),
        (
            Verb::Symbols,
            json!([symbol("work", uri, 2), symbol("rest", uri, 5)]),
        ),
        (Verb::Symbols, tree),
        (Verb::Callers, calls("from")),
        (Verb::Callees, calls("to")),
    ];
    for (verb, raw) in shapes {
        let text = render_with_source(
            Surface::Cli,
            verb,
            root,
            Some(uri),
            raw.clone(),
            ListOptions {
                external: true,
                ..ListOptions::default()
            },
            &BTreeSet::new(),
            |_, _| Ok("fn work() {}".into()),
            |_| Ok(json!([])),
        )
        .unwrap();
        let annotated = json_targets(verb, root, Some(uri), raw.clone()).unwrap();
        let mut targets = Vec::new();
        json_target_values(&annotated, &mut targets);
        targets.sort();
        let printed = text_positions(&text);
        assert!(!printed.is_empty(), "{verb:?}: {text}");
        assert_eq!(targets, printed, "{verb:?}: {text}");
        assert_eq!(without_targets(&annotated), raw, "{verb:?}");
        if matches!(verb, Verb::Callers | Verb::Callees) {
            for (annotated, raw) in annotated
                .as_array()
                .unwrap()
                .iter()
                .zip(raw.as_array().unwrap())
            {
                assert_eq!(annotated["fromRanges"], raw["fromRanges"], "{verb:?}");
            }
        }
    }
    let hover = json!({"contents": {"kind": "markdown", "value": "**work**"},
                       "range": at(2, 4)});
    assert_eq!(
        serde_json::to_vec(&json_targets(Verb::Hover, root, Some(uri), hover.clone()).unwrap())
            .unwrap(),
        serde_json::to_vec(&hover).unwrap()
    );
}

#[test]
fn list_verbs_hide_external_items() {
    for verb in [
        Verb::Refs,
        Verb::Impl,
        Verb::Find,
        Verb::Callers,
        Verb::Callees,
    ] {
        let item = |uri| {
            let location = json!({"uri": uri, "range": range()});
            let call = json!({"name": "work", "kind": 12, "uri": uri, "range": range(), "selectionRange": range()});
            match verb {
                Verb::Refs | Verb::Impl => location,
                Verb::Find => json!({"name": "work", "kind": 12, "location": location}),
                Verb::Callers => json!({"from": call}),
                Verb::Callees => json!({"to": call}),
                _ => unreachable!(),
            }
        };
        let inside = item("file:///checkout/lib.rs");
        let outside = item("file:///other/lib.rs");
        let other = item("file:///sdk/lib.rs");
        let calls = json!([inside, outside, other, outside]);
        let entry = |path| match verb {
            Verb::Refs | Verb::Impl => format!("{path}\n  2:3\n"),
            Verb::Find => format!("function work  {path}:2:3\n"),
            _ => format!("{path}\n  2:3  work\n"),
        };
        let hidden = if verb == Verb::Find { 3 } else { 2 };
        assert_eq!(
            render(
                Surface::Cli,
                verb,
                Path::new("/checkout"),
                None,
                calls.clone(),
                ListOptions::default(),
                &BTreeSet::new(),
                |_| {
                    assert!(matches!(verb, Verb::Refs | Verb::Callers | Verb::Find));
                    Ok(json!([]))
                }
            )
            .unwrap(),
            format!(
                "{}{hidden} outside the checkout hidden; add --external to show them\n",
                entry("lib.rs")
            )
        );
        assert_eq!(
            render(
                Surface::Cli,
                verb,
                Path::new("/checkout"),
                None,
                calls,
                ListOptions {
                    external: true,
                    ..ListOptions::default()
                },
                &BTreeSet::new(),
                |_| {
                    assert!(matches!(verb, Verb::Refs | Verb::Callers | Verb::Find));
                    Ok(json!([]))
                }
            )
            .unwrap(),
            if verb == Verb::Find {
                format!(
                    "{}{}{}{}",
                    entry("lib.rs"),
                    entry("/other/lib.rs"),
                    entry("/sdk/lib.rs"),
                    entry("/other/lib.rs")
                )
            } else {
                format!(
                    "{}{}{}",
                    entry("lib.rs"),
                    entry("/other/lib.rs"),
                    entry("/sdk/lib.rs")
                )
            }
        );
        assert_eq!(
            render(
                Surface::Cli,
                verb,
                Path::new("/checkout"),
                None,
                json!([outside]),
                ListOptions::default(),
                &BTreeSet::new(),
                |_| panic!("no flag must not request symbols")
            )
            .unwrap(),
            "no results\n1 outside the checkout hidden; add --external to show them\n"
        );
    }
}

#[test]
fn find_scope_preserves_ranked_order() {
    let symbol =
        |name, uri| json!({"name": name, "kind": 12, "location": {"uri": uri, "range": range()}});
    let root = Path::new("/checkout");
    let ranked = rank_find(
        root,
        "work",
        json!([
            symbol("rework", "file:///checkout/lib.rs"),
            symbol("work", "file:///outside/lib.rs"),
            symbol("worker", "file:///checkout/lib.rs"),
            symbol("work", "file:///checkout/lib.rs")
        ]),
    )
    .unwrap();
    assert_eq!(
        render(
            Surface::Cli,
            Verb::Find,
            root,
            None,
            ranked.clone(),
            ListOptions {
                external: true,
                ..ListOptions::default()
            },
            &BTreeSet::new(),
            |_| Ok(json!([]))
        )
        .unwrap(),
        "function work  lib.rs:2:3\nfunction worker  lib.rs:2:3\nfunction rework  lib.rs:2:3\nfunction work  /outside/lib.rs:2:3\n"
    );
    assert_eq!(
        render(
            Surface::Cli,
            Verb::Find,
            root,
            None,
            ranked,
            ListOptions::default(),
            &BTreeSet::new(),
            |_| Ok(json!([]))
        )
        .unwrap(),
        "function work  lib.rs:2:3\nfunction worker  lib.rs:2:3\nfunction rework  lib.rs:2:3\n1 outside the checkout hidden; add --external to show them\n"
    );
}

#[test]
fn single_answer_verbs_ignore_scope() {
    let location = json!({"uri": "file:///outside/lib.rs", "range": range()});
    for (verb, result, expected) in [
        (Verb::Def, location.clone(), "/outside/lib.rs:2:3\n"),
        (
            Verb::Symbols,
            json!([{"name": "work", "kind": 12, "location": location}]),
            "function work  /outside/lib.rs:2:3\n",
        ),
        (Verb::Hover, json!({"contents": "docs"}), "docs\n"),
    ] {
        for external in [false, true] {
            assert_eq!(
                render(
                    Surface::Cli,
                    verb,
                    Path::new("/checkout"),
                    None,
                    result.clone(),
                    ListOptions {
                        external,
                        ..ListOptions::default()
                    },
                    &BTreeSet::new(),
                    |_| panic!("no flag must not request symbols")
                )
                .unwrap(),
                expected
            );
        }
    }
}

#[test]
fn symbols_require_exact_names_and_ambiguity_is_not_a_guess() {
    let symbol = |name| json!({"name": name, "kind": 12, "location": {"uri": "file:///checkout/lib.rs", "range": range()}});
    assert!(matches!(
        resolve_symbol(Path::new("/checkout"), "work", json!([symbol("worker")])).unwrap(),
        SymbolResolution::Missing { .. }
    ));
    assert!(matches!(
        resolve_symbol(
            Path::new("/checkout"),
            "work",
            json!([symbol("worker"), symbol("work")])
        )
        .unwrap(),
        SymbolResolution::Unique(_)
    ));
    let SymbolResolution::Ambiguous(symbols) = resolve_symbol(
        Path::new("/checkout"),
        "work",
        json!([symbol("work"), symbol("work")]),
    )
    .unwrap() else {
        panic!("ambiguous symbol");
    };
    insta::assert_snapshot!(render_ambiguous(Path::new("/checkout"), "work", &symbols).unwrap(), @"
    ambiguous: 2 symbols named work; rerun with one of these names or a position
    function work  lib.rs:2:3
    function work  lib.rs:2:3
    ");
}

#[test]
fn unavailable_and_indexing_errors_preserve_skill_exit_contract() {
    assert_eq!(
        Output::Answer {
            result: Value::Null,
            document_uri: None
        }
        .exit_code(),
        0
    );
    assert_eq!(
        Output::NotFound {
            listed_symbols: 0,
            unresolved: 0,
            name: "missing".into(),
            symbols: vec![]
        }
        .exit_code(),
        5
    );
    assert_eq!(
        Output::Ambiguous {
            unresolved: 0,
            name: "work".into(),
            symbols: vec![]
        }
        .exit_code(),
        6
    );
    let reasons = [
        UnavailableReason::NoneConfigured,
        UnavailableReason::Crashed,
        UnavailableReason::Stopped(crate::lsp::registry::StopReason::CheckoutRemoved),
        UnavailableReason::StoppedByHand,
        UnavailableReason::Stopped(crate::lsp::registry::StopReason::Idle),
        UnavailableReason::Stopped(crate::lsp::registry::StopReason::Evicted),
        UnavailableReason::Stopped(crate::lsp::registry::StopReason::TeamDone),
    ];
    let lines = reasons
        .into_iter()
        .map(|reason| {
            let error = QueryErr::from(ServerErr::Unavailable {
                root: "/checkout".into(),
                reason,
            });
            assert_eq!(error.exit_code(), 3);
            assert!(error.server_error().is_some());
            error.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(lines, @"
    no language server for /checkout (none configured); use grep
    no language server for /checkout (stopped: crashed; see rimz lsp status); use grep
    no language server for /checkout (stopped: checkout removed); use grep
    no language server for /checkout (stopped by hand); use grep
    no language server for /checkout (stopped: idle); use grep
    no language server for /checkout (stopped: evicted); use grep
    no language server for /checkout (stopped: team done); use grep
    ");
    let indexing = QueryErr::from(ServerErr::Indexing {
        server: "rust".into(),
        seconds: 47,
    });
    assert_eq!(indexing.exit_code(), 4);
    let endings = [0, 47, 599, 600, 601].map(|seconds| {
        ServerErr::Indexing {
            server: "rust".into(),
            seconds,
        }
        .to_string()
    });
    assert_eq!(
        endings,
        [0, 47, 599, 600, 601].map(|seconds| format!(
            "rust still indexing after {seconds}s; {}",
            if seconds < 600 {
                "rerun to keep waiting"
            } else {
                "use grep for this question and retry on the next"
            }
        ))
    );
    insta::assert_snapshot!(indexing.to_string(), @"rust still indexing after 47s; rerun to keep waiting");
    for error in [
        ServerErr::Unanswered {
            server: "rust".into(),
            seconds: 60,
        },
        ServerErr::Indexing {
            server: "rust".into(),
            seconds: 599,
        },
        ServerErr::Indexing {
            server: "rust".into(),
            seconds: 600,
        },
        ServerErr::MemoryShort {
            root: "/checkout".into(),
            server: "rust".into(),
            shortfall: None,
        },
        ServerErr::MemoryShort {
            root: "/checkout".into(),
            server: "rust".into(),
            shortfall: Some(Box::new(crate::lsp::admission::Shortfall {
                root: "/checkout".into(),
                server: "rust".into(),
                estimate_bytes: 90_000,
                headroom: crate::lsp::admission::Headroom {
                    available_bytes: 5000,
                    swap_free_bytes: 50_000,
                    reserve_bytes: 1000,
                },
                holders: vec![],
            })),
        },
        ServerErr::MemoryPressure {
            root: "/checkout".into(),
            server: "rust".into(),
        },
    ] {
        let error = QueryErr::from(error);
        assert_eq!(error.exit_code(), 4);
        assert!(error.server_error().is_some());
        let message = error.to_string();
        if matches!(
            error,
            QueryErr::Server(ServerErr::MemoryShort { .. } | ServerErr::MemoryPressure { .. })
        ) {
            assert!(
                message.starts_with("language server rust for /checkout "),
                "{error}"
            );
        }
        let rerun = message.ends_with("rerun to keep waiting");
        let grep = message.ends_with("use grep for this question and retry on the next");
        assert_ne!(rerun, grep, "{error}");
        assert_eq!(
            rerun,
            matches!(
                error,
                QueryErr::Server(ServerErr::Indexing {
                    seconds: 0..600,
                    ..
                })
            ),
            "{error}"
        );
    }
    for error in [
        QueryErr::UncoveredExtension {
            extension: Some("txt".into()),
            coverage: BTreeMap::new(),
        },
        QueryErr::UncoveredExtension {
            extension: None,
            coverage: BTreeMap::new(),
        },
        QueryErr::NoNavigatingServer {
            root: "/checkout".into(),
        },
        QueryErr::MultipleServers {
            root: "/checkout".into(),
            servers: BTreeSet::from(["rust".into(), "other".into()]),
            hint: Some(Surface::Cli),
        },
        QueryErr::Failed(LspErr::Protocol("bad query".into())),
    ] {
        assert_eq!(
            (error.exit_code(), error.server_error().is_some()),
            (1, false)
        );
    }
}

#[test]
fn editor_positions_are_one_based_and_symbols_are_not_guessed() {
    assert_eq!(
        Target::parse(Verb::Symbols, "src/lib.rs:2:3").unwrap(),
        Target::File("src/lib.rs:2:3".into())
    );
    assert_eq!(
        Target::parse(Verb::Find, "src/lib.rs:2:3").unwrap(),
        Target::Find("src/lib.rs:2:3".into())
    );
    assert_eq!(
        Target::parse(Verb::Def, "src/lib.rs:2:3").unwrap(),
        Target::Position {
            path: "src/lib.rs".into(),
            position: Position {
                line: 1,
                character: 2
            },
        }
    );
    assert_eq!(
        Target::parse(Verb::Def, "MuxBackend").unwrap(),
        Target::Symbol("MuxBackend".into())
    );
    assert!(Target::parse(Verb::Def, "src/lib.rs:0:1").is_err());
    assert_eq!(
        Target::parse(Verb::Def, "Type::method").unwrap(),
        Target::Symbol("Type::method".into())
    );
}

#[test]
fn file_qualified_targets_split_at_the_first_separator() {
    for (raw, file, name) in [
        ("src/lib.rs::Type::method", "src/lib.rs", "Type::method"),
        ("lib.rs::method", "lib.rs", "method"),
        ("../a/lib.rs::Type::method", "../a/lib.rs", "Type::method"),
        (".../a/lib.rs::method", ".../a/lib.rs", "method"),
    ] {
        assert_eq!(
            Target::parse(Verb::Def, raw).unwrap(),
            Target::Symbol(raw.into())
        );
        assert_eq!(file_qualified(raw), Some((file, name)));
        assert_eq!(
            Target::parse(Verb::Def, raw).unwrap().path(),
            Some(Path::new(file))
        );
    }
    for raw in [
        "Type::method",
        "crate::deep::pathed",
        "rimz::store::Store",
        "..Default::default",
    ] {
        assert_eq!(file_qualified(raw), None, "{raw}");
        assert_eq!(Target::parse(Verb::Def, raw).unwrap().path(), None);
    }
    assert!(matches!(
        Target::parse(Verb::Def, "src/lib.rs:2:3").unwrap(),
        Target::Position { .. }
    ));
}

fn named_checkout(text: &str) -> tempfile::TempDir {
    let checkout = tempfile::tempdir().unwrap();
    std::fs::write(checkout.path().join("lib.rs"), text).unwrap();
    checkout
}

fn locate_err(checkout: &tempfile::TempDir, raw: &str) -> (i32, String) {
    let error = QueryErr::from(
        Target::locate(Verb::Hover, raw, checkout.path(), Path::new("")).unwrap_err(),
    );
    (error.exit_code(), error.to_string())
}

fn located(line: u32, character: u32) -> Target {
    Target::Position {
        path: "lib.rs".into(),
        position: Position { line, character },
    }
}

#[test]
fn line_names_resolve_to_utf16_columns() {
    let checkout = named_checkout("fn other() {}\n\t/* 🦀 é */ let batch = 1;\n");
    assert_eq!(
        Target::locate(Verb::Def, "lib.rs:2:batch", checkout.path(), Path::new("")).unwrap(),
        located(1, 16)
    );
}

#[test]
fn line_names_match_whole_identifiers_only() {
    let checkout = named_checkout("batched rebatch r#batch\n");
    assert_eq!(
        locate_err(&checkout, "lib.rs:1:batch").0,
        5,
        "a longer identifier or a raw identifier is not the name"
    );
}

#[test]
fn line_names_list_every_occurrence_when_repeated() {
    let checkout = named_checkout("let batch = batch + 1;\n");
    let (exit, message) = locate_err(&checkout, "lib.rs:1:batch");
    assert_eq!(
        (exit, message.as_str()),
        (
            6,
            "ambiguous: batch appears 2 times on lib.rs:1; rerun with one of these targets:\n\
             lib.rs:1:5\nlib.rs:1:13"
        )
    );
    let parsed: Vec<_> = message
        .lines()
        .skip(1)
        .map(|target| Target::locate(Verb::Def, target, checkout.path(), Path::new("")).unwrap())
        .collect();
    assert_eq!(parsed, [located(0, 4), located(0, 12)]);
}

#[test]
fn line_names_absent_from_the_line_show_it() {
    let checkout = named_checkout("fn first() {}\n    let other = 1;   \n");
    assert_eq!(
        locate_err(&checkout, "lib.rs:2:batch"),
        (
            5,
            "not found: batch on lib.rs:2, which reads: let other = 1;\n\
             rerun with a line that names batch, or with batch alone"
                .to_owned()
        )
    );
}

#[test]
fn line_names_outside_the_file_fail_with_its_line_count() {
    let checkout = named_checkout("one\ntwo\n");
    assert_eq!(
        [
            locate_err(&checkout, "lib.rs:0:batch"),
            locate_err(&checkout, "lib.rs:3:batch")
        ],
        [
            (
                1,
                "lib.rs:0 is not a line; lines count from 1 and lib.rs has 2".to_owned()
            ),
            (
                1,
                "lib.rs:3 is past the end of lib.rs, which has 2 lines".to_owned()
            ),
        ]
    );
}

#[test]
fn line_names_read_crlf_lines_as_lf_lines() {
    let lf = named_checkout("fn a() {}\nlet batch = 1;\n");
    let crlf = named_checkout("fn a() {}\r\nlet batch = 1;\r\n");
    let [lf, crlf] = [&lf, &crlf].map(|checkout| {
        Target::locate(Verb::Def, "lib.rs:2:batch", checkout.path(), Path::new("")).unwrap()
    });
    assert_eq!((lf, crlf), (located(1, 4), located(1, 4)));
}

#[test]
fn line_names_leave_digits_a_column() {
    let checkout = named_checkout("fn example() {}\n");
    assert_eq!(
        Target::locate(Verb::Def, "lib.rs:1:4", checkout.path(), Path::new("")).unwrap(),
        located(0, 3)
    );
}

#[test]
fn line_names_refuse_a_qualified_tail() {
    let checkout = named_checkout("impl Store { fn open() {} }\n");
    assert_eq!(
        locate_err(&checkout, "lib.rs:1:Store::open"),
        (
            1,
            "lib.rs:1:Store::open names a qualified symbol; path:line:name takes one \
             identifier: use lib.rs:1:open"
                .to_owned()
        )
    );
}

#[test]
fn line_names_keep_the_invalid_position_error_for_other_text() {
    let checkout = named_checkout("fn example() {}\n");
    assert_eq!(
        locate_err(&checkout, "lib.rs:12:1abc"),
        (
            1,
            "language-server protocol: invalid position lib.rs:12:1abc; use path:line:col with \
             1-based line and column, or path:line:name"
                .to_owned()
        )
    );
}

#[test]
fn file_qualified_names_resolve_among_the_named_files() {
    let root = Path::new("/checkout");
    let symbols = json!(["/checkout/a/lib.rs", "/checkout/b/lib.rs", "/outside/a/lib.rs"].map(|file| json!({"name": "method", "containerName": "Type", "kind": 6, "location": {"uri": format!("file://{file}"), "range": range()}})));
    let unique = |name| match resolve_symbol(root, name, symbols.clone()).unwrap() {
        SymbolResolution::Unique(symbol) => symbol.location.uri,
        _ => panic!("{name} must be unique"),
    };
    assert!(matches!(
        resolve_symbol(root, "Type::method", symbols.clone()).unwrap(),
        SymbolResolution::Ambiguous(found) if found.len() == 3
    ));
    for name in [
        "a/lib.rs::Type::method",
        "a/lib.rs::method",
        "/checkout/a/lib.rs::Type::method",
    ] {
        assert_eq!(unique(name), "file:///checkout/a/lib.rs", "{name}");
    }
    assert_eq!(
        unique("b/lib.rs::Type::method"),
        "file:///checkout/b/lib.rs"
    );
    assert!(matches!(
        resolve_symbol(root, "lib.rs::Type::method", symbols.clone()).unwrap(),
        SymbolResolution::Ambiguous(found) if found.len() == 2
    ));
    let SymbolResolution::Missing { candidates } =
        resolve_symbol(root, "c.rs::Type::method", symbols.clone()).unwrap()
    else {
        panic!("a file without the symbol must miss")
    };
    assert_eq!(candidates.len(), 3);

    let checkout = tempfile::tempdir().unwrap();
    let root = checkout.path();
    std::fs::create_dir(root.join("a")).unwrap();
    for file in ["lib.rs", "a/lib.rs"] {
        std::fs::write(root.join(file), "").unwrap();
    }
    let uri = |file| {
        url::Url::from_file_path(root.join(file))
            .unwrap()
            .to_string()
    };
    let symbols = json!(["lib.rs", "a/lib.rs"].map(|file| json!({"name": "method", "containerName": "Type", "kind": 6, "location": {"uri": uri(file), "range": range()}})));
    for (name, file) in [
        ("lib.rs::Type::method", "lib.rs"),
        ("./a/lib.rs::Type::method", "a/lib.rs"),
    ] {
        assert!(
            matches!(resolve_symbol(root, name, symbols.clone()).unwrap(),
                SymbolResolution::Unique(symbol) if symbol.location.uri == uri(file)),
            "{name}"
        );
    }
    assert!(matches!(
        resolve_symbol(root, "../a/lib.rs::Type::method", symbols).unwrap(),
        SymbolResolution::Missing { .. }
    ));
}

#[test]
fn outline_candidates_distinguish_nested_namesake_containers() {
    let span = |line, start, end| json!({"start":{"line":line,"character":start},"end":{"line":line,"character":end}});
    let node = |name, kind, line, start, children| json!({"name":name,"kind":kind,"range":span(line, 0, 30),"selectionRange":span(line, start, start + 7),"children":children});
    let outline: Symbols = serde_json::from_value(json!([
        node(
            "Greeter",
            5,
            0,
            6,
            json!([
                node("greet", 6, 1, 8, json!([])),
                node(
                    "Greeter",
                    5,
                    3,
                    10,
                    json!([node("greet", 6, 4, 12, json!([]))])
                )
            ])
        ),
        node("Other", 5, 6, 6, json!([node("greet", 6, 7, 8, json!([]))]))
    ]))
    .unwrap();
    let root = Path::new("/checkout");
    let candidates = outline_candidates("file:///checkout/app.py", "greet", &outline);
    let matched = match_symbols(root, "Greeter::greet", candidates.clone()).unwrap();
    assert!(matches!(matched, SymbolResolution::Ambiguous(_)));
    assert_eq!(
        prefer_exact(root, "Greeter::greet", matched.into_symbols())
            .unwrap()
            .len(),
        2
    );
    let matched = match_symbols(root, "Greeter::Greeter::greet", candidates).unwrap();
    assert!(matches!(matched, SymbolResolution::Unique(_)));
    assert_eq!(matched.into_symbols()[0].location.range.start.line, 4);
}

#[test]
fn execute_refuses_a_target_its_verb_cannot_answer() {
    let entry: crate::lsp::registry::Entry = serde_json::from_value(json!({
        "root": "/checkout", "project": null, "server": "rust", "nonce": "n",
        "broker_pid": 0, "broker_start_token": "t", "server_pid": null,
        "server_start_token": null, "state": crate::lsp::registry::State::Ready,
        "started_at_ms": 0, "ready_at_ms": null, "estimate_bytes": 0, "settings_hash": "h",
        "request_count": 0, "last_request_at_ms": null, "peak_rss_kb": 0, "leases": []
    }))
    .unwrap();
    for (verb, target) in [
        (Verb::Symbols, Target::Symbol("Type".into())),
        (Verb::Find, Target::File("src/lib.rs".into())),
        (Verb::Def, Target::Find("Type".into())),
        (Verb::Refs, Target::File("src/lib.rs".into())),
    ] {
        let Err(error) = execute(&entry, &BTreeMap::new(), verb, &target) else {
            panic!("{verb:?} {target:?} answered");
        };
        assert!(
            error.to_string().contains("cannot answer target"),
            "{verb:?} {target:?}: {error}"
        );
    }
}

fn stopped_entry(
    root: &Path,
    server: &str,
    kind: Option<crate::config::LspServerKind>,
) -> crate::lsp::registry::Entry {
    serde_json::from_value(json!({
        "root": root,
        "project": null,
        "server": server,
        "kind": kind,
        "nonce": "n",
        "broker_pid": 0,
        "broker_start_token": "t",
        "server_pid": null,
        "server_start_token": null,
        "state": crate::lsp::registry::State::Stopped {
            reason: crate::lsp::registry::StopReason::MemoryPressure,
            at_ms: 0,
        },
        "started_at_ms": 0,
        "ready_at_ms": null,
        "estimate_bytes": 0,
        "settings_hash": "h",
        "request_count": 0,
        "last_request_at_ms": null,
        "peak_rss_kb": 0,
        "leases": []
    }))
    .unwrap()
}

fn server_config(
    command: &[&str],
    extensions: &[&str],
    kind: Option<crate::config::LspServerKind>,
) -> crate::config::LspServerConfig {
    let mut value = json!({
        "command": command,
        "extensions": extensions,
        "root-markers": ["pyproject.toml"],
    });
    if let Some(kind) = kind {
        value["kind"] = serde_json::to_value(kind).unwrap();
    }
    serde_json::from_value(value).unwrap()
}

fn selected_server(result: std::result::Result<crate::lsp::registry::Entry, QueryErr>) -> String {
    match result {
        Err(QueryErr::Server(ServerErr::MemoryPressure { server, .. })) => server,
        other => panic!("expected selected stopped entry, got {other:?}"),
    }
}

#[test]
fn implicit_selection_skips_non_navigating_servers_and_honors_named_ones() {
    use crate::config::LspServerKind;

    let root = Path::new("/checkout");
    let ruff_cfg = server_config(&["ruff", "server"], &["py"], None);
    let ty_cfg = server_config(&["ty", "server"], &["py"], None);
    let rust_cfg = server_config(
        &["rust-analyzer"],
        &["rs"],
        Some(LspServerKind::RustAnalyzer),
    );

    let py_servers = BTreeMap::from([
        ("ruff".to_owned(), ruff_cfg.clone()),
        ("ty".to_owned(), ty_cfg.clone()),
    ]);
    let py_entries = vec![
        stopped_entry(root, "ruff", Some(LspServerKind::Ruff)),
        stopped_entry(root, "ty", Some(LspServerKind::Generic)),
    ];
    for path in [Some(Path::new("app.py")), None] {
        assert_eq!(
            selected_server(select(
                root,
                &py_entries,
                &py_servers,
                None,
                path,
                Some(Surface::Cli),
            )),
            "ty",
            "path={path:?}"
        );
    }

    let legacy_py_entries = vec![
        stopped_entry(root, "ruff", None),
        stopped_entry(root, "ty", None),
    ];
    for path in [Some(Path::new("app.py")), None] {
        assert_eq!(
            selected_server(select(
                root,
                &legacy_py_entries,
                &py_servers,
                None,
                path,
                Some(Surface::Cli),
            )),
            "ty",
            "legacy path={path:?}"
        );
    }

    for path in [Some(Path::new("app.py")), None] {
        assert_eq!(
            selected_server(select(
                root,
                &py_entries,
                &py_servers,
                Some("ruff"),
                path,
                Some(Surface::Cli),
            )),
            "ruff",
            "named path={path:?}"
        );
    }

    let ruff_only_servers = BTreeMap::from([("ruff".to_owned(), ruff_cfg.clone())]);
    for entries in [
        vec![stopped_entry(root, "ruff", Some(LspServerKind::Ruff))],
        vec![stopped_entry(root, "ruff", None)],
    ] {
        let path_err = select(
            root,
            &entries,
            &ruff_only_servers,
            None,
            Some(Path::new("app.py")),
            Some(Surface::Cli),
        )
        .unwrap_err();
        assert_eq!(
            (path_err.exit_code(), path_err.server_error().is_some()),
            (1, false),
            "{path_err}"
        );
        assert_eq!(
            path_err.to_string(),
            "no language server handles .py files; use grep for this target"
        );

        let pathless_err = select(
            root,
            &entries,
            &ruff_only_servers,
            None,
            None,
            Some(Surface::Cli),
        )
        .unwrap_err();
        assert_eq!(
            (
                pathless_err.exit_code(),
                pathless_err.server_error().is_some()
            ),
            (1, false),
            "{pathless_err}"
        );
        assert!(
            !pathless_err.to_string().contains("()"),
            "no empty coverage parens: {pathless_err}"
        );

        assert_eq!(
            selected_server(select(
                root,
                &entries,
                &ruff_only_servers,
                Some("ruff"),
                Some(Path::new("app.py")),
                Some(Surface::Cli),
            )),
            "ruff"
        );
    }

    let mixed_servers =
        BTreeMap::from([("ruff".to_owned(), ruff_cfg), ("rust".to_owned(), rust_cfg)]);
    let mixed_entries = vec![
        stopped_entry(root, "ruff", Some(LspServerKind::Ruff)),
        stopped_entry(root, "rust", Some(LspServerKind::RustAnalyzer)),
    ];
    let py_err = select(
        root,
        &mixed_entries,
        &mixed_servers,
        None,
        Some(Path::new("app.py")),
        Some(Surface::Cli),
    )
    .unwrap_err();
    assert_eq!(
        py_err.to_string(),
        "no language server handles .py files (rust covers .rs); use grep for this target"
    );
    assert_eq!(
        selected_server(select(
            root,
            &mixed_entries,
            &mixed_servers,
            None,
            None,
            Some(Surface::Cli),
        )),
        "rust"
    );

    let only_ruff_running = vec![stopped_entry(root, "ruff", Some(LspServerKind::Ruff))];
    for path in [Some(Path::new("app.py")), None] {
        let err = select(
            root,
            &only_ruff_running,
            &py_servers,
            None,
            path,
            Some(Surface::Cli),
        )
        .unwrap_err();
        assert_eq!(
            (err.exit_code(), err.server_error().is_some()),
            (3, true),
            "path={path:?}: {err}"
        );
    }

    let wrapper_as_ruff = server_config(&["my-ruff"], &["py"], Some(LspServerKind::Ruff));
    let edited_to_ruff_servers = BTreeMap::from([
        ("my-ruff".to_owned(), wrapper_as_ruff),
        ("ty".to_owned(), ty_cfg),
    ]);
    let frozen_generic_entries = vec![
        stopped_entry(root, "my-ruff", Some(LspServerKind::Generic)),
        stopped_entry(root, "ty", Some(LspServerKind::Ty)),
    ];
    for path in [Some(Path::new("app.py")), None] {
        assert_eq!(
            selected_server(select(
                root,
                &frozen_generic_entries,
                &edited_to_ruff_servers,
                None,
                path,
                Some(Surface::Cli),
            )),
            "ty",
            "edited generic->ruff must skip live row: path={path:?}"
        );
    }
    let edited_to_generic_servers = BTreeMap::from([(
        "my-tool".to_owned(),
        server_config(&["my-tool"], &["py"], Some(LspServerKind::Generic)),
    )]);
    let frozen_ruff_entries = vec![stopped_entry(root, "my-tool", Some(LspServerKind::Ruff))];
    for path in [Some(Path::new("app.py")), None] {
        assert_eq!(
            selected_server(select(
                root,
                &frozen_ruff_entries,
                &edited_to_generic_servers,
                None,
                path,
                Some(Surface::Cli),
            )),
            "my-tool",
            "edited ruff->generic must select live row: path={path:?}"
        );
    }
    let unconfigured_entries = vec![
        stopped_entry(root, "orphan-ruff", Some(LspServerKind::Ruff)),
        stopped_entry(root, "orphan-nav", Some(LspServerKind::Generic)),
    ];
    assert_eq!(
        selected_server(select(
            root,
            &unconfigured_entries,
            &BTreeMap::new(),
            None,
            None,
            Some(Surface::Cli),
        )),
        "orphan-nav",
        "unconfigured rows must fall back to Entry.kind"
    );
}

#[test]
fn mcp_footers_and_multiple_server_hints_name_no_cli_flags() {
    use crate::config::LspServerKind;

    let root = Path::new("/checkout");
    let loc = |path: &str, line: u32| {
        json!({
            "uri": format!("file://{path}"),
            "range": {
                "start": {"line": line, "character": 0},
                "end": {"line": line, "character": 4},
            }
        })
    };
    let result = json!([
        loc("/checkout/src/a.rs", 0),
        loc("/checkout/src/a.rs", 1),
        loc("/checkout/tests/a.rs", 0),
        loc("/outside/dep.rs", 0),
    ]);
    let options = ListOptions {
        external: false,
        limit: NonZeroUsize::new(1),
        no_tests: true,
    };
    let dirty = BTreeSet::new();

    let cli = render(
        Surface::Cli,
        Verb::Refs,
        root,
        None,
        result.clone(),
        options,
        &dirty,
        |_| Ok(Value::Null),
    )
    .unwrap();
    assert!(cli.contains("1 more; add --limit N or --all"), "{cli}");
    assert!(
        cli.contains("1 outside the checkout hidden; add --external to show them"),
        "{cli}"
    );
    assert!(
        cli.contains("1 test references hidden; drop --no-tests to show them"),
        "{cli}"
    );

    let mcp = render(
        Surface::Mcp,
        Verb::Refs,
        root,
        None,
        result,
        options,
        &dirty,
        |_| Ok(Value::Null),
    )
    .unwrap();
    assert!(mcp.contains("1 more; pass all: true"), "{mcp}");
    assert!(
        mcp.contains("1 outside the checkout hidden; pass external: true to show them"),
        "{mcp}"
    );
    assert!(
        mcp.contains("1 test references hidden; omit no_tests to show them"),
        "{mcp}"
    );
    assert!(
        !mcp.contains("--"),
        "MCP footers must never emit CLI flags: {mcp}"
    );

    let servers = BTreeMap::from([
        (
            "rust".to_owned(),
            server_config(
                &["rust-analyzer"],
                &["rs"],
                Some(LspServerKind::RustAnalyzer),
            ),
        ),
        (
            "other".to_owned(),
            server_config(&["other-lsp"], &["rs"], Some(LspServerKind::Generic)),
        ),
    ]);
    let entries = vec![
        stopped_entry(root, "rust", Some(LspServerKind::RustAnalyzer)),
        stopped_entry(root, "other", Some(LspServerKind::Generic)),
    ];

    let cli_multi = select(
        root,
        &entries,
        &servers,
        None,
        Some(Path::new("lib.rs")),
        Some(Surface::Cli),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        cli_multi,
        "multiple language servers for /checkout: other, rust; choose --server NAME"
    );

    let mcp_multi = select(
        root,
        &entries,
        &servers,
        None,
        Some(Path::new("lib.rs")),
        Some(Surface::Mcp),
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        mcp_multi,
        "multiple language servers for /checkout: other, rust; pass server: NAME"
    );

    let check_multi = select(
        root,
        &entries,
        &servers,
        None,
        Some(Path::new("lib.rs")),
        None,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        check_multi,
        "multiple language servers for /checkout: other, rust"
    );
}

#[test]
fn outline_node_matches_whole_declaration_range_to_its_own_name_not_a_nested_namesake() {
    let span = |start_line, start_col, end_line, end_col| {
        json!({
            "start": {"line": start_line, "character": start_col},
            "end": {"line": end_line, "character": end_col}
        })
    };
    let uri = "file:///checkout/app.py".to_owned();
    let outline: Symbols = serde_json::from_value(json!([{
        "name": "Outer",
        "kind": 5,
        "range": span(0, 0, 10, 0),
        "selectionRange": span(0, 6, 0, 11),
        "children": [{
            "name": "Greeter",
            "kind": 5,
            "range": span(1, 4, 9, 0),
            "selectionRange": span(1, 10, 1, 17),
            "children": [{
                "name": "greet",
                "kind": 6,
                "range": span(2, 8, 7, 0),
                "selectionRange": span(2, 12, 2, 17),
                "children": [{
                    "name": "greet",
                    "kind": 12,
                    "range": span(4, 12, 6, 0),
                    "selectionRange": span(4, 16, 4, 21),
                    "children": []
                }]
            }]
        }]
    }]))
    .unwrap();
    let mut symbols: Vec<SymbolInformation> = serde_json::from_value(json!([
        {"name": "greet", "kind": 6, "location": {"uri": uri, "range": span(2, 8, 7, 0)}},
        {"name": "greet", "kind": 12, "location": {"uri": uri, "range": span(4, 12, 6, 0)}}
    ]))
    .unwrap();
    let outlines = BTreeMap::from([(uri, outline)]);
    assert!(enrich_containers(&mut symbols, &outlines));
    assert_eq!(
        symbols
            .iter()
            .map(|symbol| symbol.container_name.as_deref())
            .collect::<Vec<_>>(),
        [Some("Outer::Greeter"), Some("Outer::Greeter::greet")]
    );
}

#[test]
fn rank_candidates_prefers_the_named_file_over_other_qualifier_matches() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("crates")).unwrap();
    std::fs::write(root.join("crates/a.rs"), "").unwrap();
    std::fs::write(root.join("crates/b.rs"), "").unwrap();
    let uri = |rel: &str| {
        url::Url::from_file_path(root.join(rel))
            .unwrap()
            .to_string()
    };
    let symbols: Vec<SymbolInformation> = serde_json::from_value(json!([
        {
            "name": "new",
            "kind": 6,
            "containerName": "Wrong",
            "location": {
                "uri": uri("crates/b.rs"),
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}}
            }
        },
        {
            "name": "new",
            "kind": 6,
            "containerName": "Right",
            "location": {
                "uri": uri("crates/a.rs"),
                "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 3}}
            }
        }
    ]))
    .unwrap();
    let ranked = rank_candidates(root, "crates/a.rs::Wrong::new", &symbols).unwrap();
    assert_eq!(
        ranked.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
        [1, 0],
        "candidates in the named file must rank ahead of qualifier matches in other files"
    );
}
