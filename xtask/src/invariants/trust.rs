use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use syn::visit::{self, Visit};

use super::{code_without_comments, is_test_source_path, lines_outside_inline_tests};

const TRUST_COVERED_CONFIG_FIELDS: &[(&str, &str)] = &[
    ("ProjectFile", "agents"),
    ("ProjectFile", "lsp"),
    ("ProjectFile", "tasks"),
    ("ProjectFile", "accounts"),
    ("ProjectAgentEntry", "name"),
    ("ProjectAgentEntry", "env"),
    ("ProjectLsp", "servers"),
];

const NOT_AN_ITEM_CONFIG_FIELDS: &[(&str, &str, &str)] = &[
    (
        "ProjectFile",
        "packs",
        "advisory pack expectations warn only and run nothing",
    ),
    (
        "ProjectPacks",
        "expect",
        "advisory pack expectations warn only and run nothing",
    ),
    (
        "ProjectFile",
        "profiles",
        "retired TOML table; never executes, refused per name",
    ),
    (
        "ProjectFile",
        "subagents",
        "retired TOML container; never executes, refused per name",
    ),
    (
        "ProjectSubagents",
        "profiles",
        "retired TOML table; never executes, refused per name",
    ),
    (
        "ProjectAgentsTable",
        "teams",
        "retired TOML table; never executes, refused per name",
    ),
];

const KNOWN_MANUAL_DESERIALIZE_STRUCTS: &[&str] =
    &["AccountValue", "ProjectAccounts", "ProjectAgents"];

const ITEM_TYPE_TO_TRUST_KIND: &[(&str, &str)] = &[
    ("Agents", "Agent"),
    ("Subagents", "Subagent"),
    ("Teams", "Team"),
    ("Traits", "Trait"),
    ("Workflows", "Workflow"),
];

const NOT_AN_ITEM_TYPES: &[(&str, &str)] = &[(
    "Skills",
    "project skills under .agents/skills/ are read directly by providers outside RimZ execution",
)];

const CONFIG_KIND_EXTRACTION_KEYS: &[(&str, &[&str])] = &[
    ("Task", &["tasks"]),
    ("Lsp", &["lsp", "servers"]),
    ("Env", &["agents"]),
    ("Account", &["accounts"]),
];

const RAW_REPO_INPUT_READERS: &[(&str, &str)] = &[
    (
        "crates/rimz/src/trust.rs",
        "trust subsystem API and relative repo input paths",
    ),
    (
        "crates/rimz/src/trust/scan.rs",
        "trust scanner hashing repository config, definitions, and workflows",
    ),
    (
        "crates/rimz/src/config/effective.rs",
        "effective config loader gated by per-item trust states",
    ),
    (
        "crates/rimz/src/config/project_file.rs",
        "read-only unread-key notices over declared ProjectFile schema",
    ),
    (
        "crates/rimz/src/config/trust_review.rs",
        "privilege review path labels for repository config items",
    ),
    (
        "crates/rimz/src/config/definitions/project.rs",
        "repository definition loader gated by per-item trust states",
    ),
    (
        "crates/rimz/src/harness/schedule/config_edit.rs",
        "project task editor mutating .rimz/config.toml before re-pinning task item",
    ),
    (
        "crates/rimz/src/launcher/lsp_admission.rs",
        "read-only malformed-config check for LSP admission hint",
    ),
    (
        "crates/rimz/src/cli/setup.rs",
        "machine ~/.rimz/config.toml path under user home, not a repository config",
    ),
];

pub(super) fn ensure_trust_covers_repo_inputs(root: &Path, files: &[PathBuf]) -> Result<()> {
    check_project_file_schema(root)?;
    let config_kinds = check_item_kinds_and_namespaces(root)?;
    check_config_extraction_and_workflow_claims(root, &config_kinds)?;
    check_raw_repo_input_readers(root, files)?;
    check_trust_coverage_tests(root)?;
    Ok(())
}

fn read_parsed_file(root: &Path, relative: &str) -> Result<syn::File> {
    let path = root.join(relative);
    let source =
        fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    syn::parse_file(&source).with_context(|| format!("parsing {}", path.display()))
}

fn derives_deserialize(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("derive") {
            return false;
        }
        let Ok(paths) = attr.parse_args_with(
            syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
        ) else {
            return false;
        };
        paths.iter().any(|path| {
            path.segments
                .last()
                .is_some_and(|seg| seg.ident == "Deserialize")
        })
    })
}

fn manual_deserialize_target(item: &syn::ItemImpl) -> Option<String> {
    let (trait_path, _) = item.trait_.as_ref()?;
    if !trait_path
        .segments
        .last()
        .is_some_and(|seg| seg.ident == "Deserialize")
    {
        return None;
    }
    let syn::Type::Path(type_path) = item.self_ty.as_ref() else {
        return None;
    };
    type_path
        .path
        .segments
        .last()
        .map(|seg| seg.ident.to_string())
}

fn check_project_file_schema(root: &Path) -> Result<()> {
    let parsed = read_parsed_file(root, "crates/rimz/src/config/project_file.rs")?;
    let mut manual_structs = BTreeSet::new();
    for item in &parsed.items {
        if super::is_cfg_test_only(super::item_attrs(item)) {
            continue;
        }
        if let syn::Item::Impl(item_impl) = item
            && let Some(target) = manual_deserialize_target(item_impl)
        {
            manual_structs.insert(target);
        }
    }

    let expected_manual: BTreeSet<String> = KNOWN_MANUAL_DESERIALIZE_STRUCTS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    if manual_structs != expected_manual {
        bail!(
            "crates/rimz/src/config/project_file.rs manual Deserialize structs drifted: expected {:?}, found {:?}",
            expected_manual,
            manual_structs
        );
    }

    let mut actual_fields = BTreeSet::new();
    for item in &parsed.items {
        if super::is_cfg_test_only(super::item_attrs(item)) {
            continue;
        }
        let syn::Item::Struct(item_struct) = item else {
            continue;
        };
        let struct_name = item_struct.ident.to_string();
        if !derives_deserialize(&item_struct.attrs) && !manual_structs.contains(&struct_name) {
            continue;
        }
        if let syn::Fields::Named(named) = &item_struct.fields {
            for field in &named.named {
                if let Some(ident) = &field.ident {
                    actual_fields.insert((struct_name.clone(), ident.to_string()));
                }
            }
        }
    }

    let mut expected_fields = BTreeSet::new();
    for &(struct_name, field_name) in TRUST_COVERED_CONFIG_FIELDS {
        expected_fields.insert((struct_name.to_owned(), field_name.to_owned()));
    }
    for &(struct_name, field_name, _) in NOT_AN_ITEM_CONFIG_FIELDS {
        expected_fields.insert((struct_name.to_owned(), field_name.to_owned()));
    }

    let uncovered: Vec<String> = actual_fields
        .difference(&expected_fields)
        .map(|(s, f)| format!("{s}::{f}"))
        .collect();
    let stale: Vec<String> = expected_fields
        .difference(&actual_fields)
        .map(|(s, f)| format!("{s}::{f}"))
        .collect();

    if !uncovered.is_empty() || !stale.is_empty() {
        let mut msg = String::from(
            "crates/rimz/src/config/project_file.rs schema must classify every Deserialize field as either a trust item or an explicit reasoned not-an-item entry",
        );
        if !uncovered.is_empty() {
            msg.push_str("\nuncovered fields: ");
            msg.push_str(&uncovered.join(", "));
        }
        if !stale.is_empty() {
            msg.push_str("\nstale gate entries: ");
            msg.push_str(&stale.join(", "));
        }
        bail!("{msg}");
    }
    Ok(())
}

fn enum_variants(parsed: &syn::File, enum_name: &str) -> Result<BTreeSet<String>> {
    for item in &parsed.items {
        if let syn::Item::Enum(item_enum) = item
            && item_enum.ident == enum_name
        {
            return Ok(item_enum
                .variants
                .iter()
                .map(|variant| variant.ident.to_string())
                .collect());
        }
    }
    bail!("missing enum `{enum_name}`")
}

fn const_variant_array(
    parsed: &syn::File,
    type_name: &str,
    const_name: &str,
) -> Result<BTreeSet<String>> {
    for item in &parsed.items {
        let syn::Item::Impl(item_impl) = item else {
            continue;
        };
        if !matches!(item_impl.self_ty.as_ref(), syn::Type::Path(ty) if ty.path.is_ident(type_name))
        {
            continue;
        }
        for impl_item in &item_impl.items {
            let syn::ImplItem::Const(item_const) = impl_item else {
                continue;
            };
            if item_const.ident != const_name {
                continue;
            }
            let syn::Expr::Array(array) = &item_const.expr else {
                bail!("{type_name}::{const_name} must be an array literal");
            };
            let mut variants = BTreeSet::new();
            for elem in &array.elems {
                let syn::Expr::Path(expr_path) = elem else {
                    bail!("{type_name}::{const_name} must list enum variants directly");
                };
                if let Some(last) = expr_path.path.segments.last() {
                    variants.insert(last.ident.to_string());
                }
            }
            return Ok(variants);
        }
    }
    bail!("missing `const {type_name}::{const_name}`")
}

fn find_fn_block<'a>(parsed: &'a syn::File, fn_name: &str) -> Option<&'a syn::Block> {
    for item in &parsed.items {
        match item {
            syn::Item::Fn(func) if func.sig.ident == fn_name => {
                return Some(func.block.as_ref());
            }
            syn::Item::Impl(block) => {
                for impl_item in &block.items {
                    if let syn::ImplItem::Fn(method) = impl_item
                        && method.sig.ident == fn_name
                    {
                        return Some(&method.block);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn find_const_str(parsed: &syn::File, const_name: &str) -> Option<String> {
    for item in &parsed.items {
        if let syn::Item::Const(item_const) = item
            && item_const.ident == const_name
            && let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(lit_str),
                ..
            }) = item_const.expr.as_ref()
        {
            return Some(lit_str.value());
        }
    }
    None
}

#[derive(Default)]
struct AstCollector {
    path_pairs: BTreeSet<(String, String)>,
    path_tails: BTreeSet<String>,
    literals: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for AstCollector {
    fn visit_path(&mut self, path: &'ast syn::Path) {
        let idents: Vec<String> = path
            .segments
            .iter()
            .map(|seg| seg.ident.to_string())
            .collect();
        if let Some(last) = idents.last() {
            self.path_tails.insert(last.clone());
        }
        for pair in idents.windows(2) {
            self.path_pairs.insert((pair[0].clone(), pair[1].clone()));
        }
        visit::visit_path(self, path);
    }

    fn visit_lit_str(&mut self, node: &'ast syn::LitStr) {
        self.literals.insert(node.value());
    }
}

fn collect_block(block: &syn::Block) -> AstCollector {
    let mut collector = AstCollector::default();
    collector.visit_block(block);
    collector
}

fn collect_match_arm_pairs(
    block: &syn::Block,
    enum_prefix: &str,
) -> BTreeMap<String, AstCollector> {
    struct ArmFinder<'a> {
        enum_prefix: &'a str,
        arms: BTreeMap<String, AstCollector>,
    }

    impl<'ast> Visit<'ast> for ArmFinder<'_> {
        fn visit_expr_match(&mut self, expr_match: &'ast syn::ExprMatch) {
            for arm in &expr_match.arms {
                let mut pat_collector = AstCollector::default();
                pat_collector.visit_pat(&arm.pat);
                let mut body_collector = AstCollector::default();
                body_collector.visit_expr(&arm.body);
                for (prefix, variant) in pat_collector.path_pairs {
                    if prefix == self.enum_prefix {
                        let entry = self.arms.entry(variant).or_default();
                        entry
                            .path_pairs
                            .extend(body_collector.path_pairs.iter().cloned());
                        entry
                            .path_tails
                            .extend(body_collector.path_tails.iter().cloned());
                        entry
                            .literals
                            .extend(body_collector.literals.iter().cloned());
                    }
                }
            }
            visit::visit_expr_match(self, expr_match);
        }
    }

    let mut finder = ArmFinder {
        enum_prefix,
        arms: BTreeMap::new(),
    };
    finder.visit_block(block);
    finder.arms
}

fn check_item_kinds_and_namespaces(root: &Path) -> Result<BTreeSet<String>> {
    let packs_ast = read_parsed_file(root, "crates/rimz/src/packs/mod.rs")?;
    let actual_item_types =
        enum_variants(&packs_ast, "ItemType").context("crates/rimz/src/packs/mod.rs")?;

    let mut expected_item_types = BTreeSet::new();
    for &(item_type, _) in ITEM_TYPE_TO_TRUST_KIND {
        expected_item_types.insert(item_type.to_owned());
    }
    for &(item_type, _) in NOT_AN_ITEM_TYPES {
        expected_item_types.insert(item_type.to_owned());
    }
    if actual_item_types != expected_item_types {
        bail!(
            "crates/rimz/src/packs/mod.rs::ItemType variants must map to a trust ItemKind or sit on NOT_AN_ITEM_TYPES: expected {:?}, found {:?}",
            expected_item_types,
            actual_item_types
        );
    }

    let item_ast = read_parsed_file(root, "crates/rimz/src/trust/item.rs")?;
    let actual_kinds =
        enum_variants(&item_ast, "ItemKind").context("crates/rimz/src/trust/item.rs")?;
    let all_kinds = const_variant_array(&item_ast, "ItemKind", "ALL")?;
    let config_kinds = const_variant_array(&item_ast, "ItemKind", "CONFIG_KINDS")?;
    let definition_kinds = const_variant_array(&item_ast, "ItemKind", "DEFINITION_KINDS")?;

    if all_kinds != actual_kinds {
        bail!(
            "ItemKind::ALL must list every ItemKind variant: expected {:?}, found {:?}",
            actual_kinds,
            all_kinds
        );
    }

    let mut partitioned = config_kinds.clone();
    partitioned.extend(definition_kinds.iter().cloned());
    partitioned.insert("Workflow".to_owned());
    if partitioned != actual_kinds || !config_kinds.is_disjoint(&definition_kinds) {
        bail!(
            "ItemKind::CONFIG_KINDS, DEFINITION_KINDS, and Workflow must partition ItemKind: all={:?}, config={:?}, def={:?}",
            actual_kinds,
            config_kinds,
            definition_kinds
        );
    }

    let mut trust_kind_to_item_type = BTreeMap::new();
    for &(item_type, trust_kind) in ITEM_TYPE_TO_TRUST_KIND {
        if !actual_kinds.contains(trust_kind) {
            bail!("ItemKind missing mapped pack ItemType target `{trust_kind}`");
        }
        trust_kind_to_item_type.insert(trust_kind, item_type);
    }

    let mut definition_item_types = BTreeMap::new();
    for kind in &definition_kinds {
        let Some(&item_type) = trust_kind_to_item_type.get(kind.as_str()) else {
            bail!(
                "ItemKind::DEFINITION_KINDS entry `{kind}` has no ITEM_TYPE_TO_TRUST_KIND mapping"
            );
        };
        definition_item_types.insert(item_type.to_owned(), kind.clone());
    }
    let expected_defs: BTreeSet<String> = definition_item_types.keys().cloned().collect();

    let from_def_block = find_fn_block(&item_ast, "from_definition_item_type")
        .context("missing ItemKind::from_definition_item_type in crates/rimz/src/trust/item.rs")?;
    let from_def_arms = collect_match_arm_pairs(from_def_block, "ItemType");
    let some_mapped_item_types: BTreeSet<String> = from_def_arms
        .iter()
        .filter(|(_, arm)| arm.path_tails.contains("Some"))
        .map(|(item_type, _)| item_type.clone())
        .collect();
    if some_mapped_item_types != expected_defs {
        bail!(
            "ItemKind::from_definition_item_type Some(...) arms must match ItemKind::DEFINITION_KINDS: expected {:?}, found {:?}",
            expected_defs,
            some_mapped_item_types
        );
    }
    for (item_type, trust_kind) in &definition_item_types {
        let mapped = from_def_arms.get(item_type).is_some_and(|arm| {
            arm.path_tails.contains("Some")
                && (arm
                    .path_pairs
                    .contains(&("Self".to_owned(), trust_kind.clone()))
                    || arm
                        .path_pairs
                        .contains(&("ItemKind".to_owned(), trust_kind.clone())))
        });
        if !mapped {
            bail!(
                "ItemKind::from_definition_item_type must map ItemType::{item_type} to Some(Self::{trust_kind})"
            );
        }
    }

    let defs_ast = read_parsed_file(root, "crates/rimz/src/config/definitions/mod.rs")?;
    let repo_defs_block = find_fn_block(&defs_ast, "repo_definition_files")
        .context("missing repo_definition_files in crates/rimz/src/config/definitions/mod.rs")?;
    let defs_collected = collect_block(repo_defs_block);
    let scanned_item_types: BTreeSet<String> = defs_collected
        .path_pairs
        .into_iter()
        .filter_map(|(prefix, variant)| (prefix == "ItemType").then_some(variant))
        .collect();
    if scanned_item_types != expected_defs {
        bail!(
            "crates/rimz/src/config/definitions/mod.rs::repo_definition_files must scan exactly the definition namespaces: expected {:?}, found {:?}",
            expected_defs,
            scanned_item_types
        );
    }

    Ok(config_kinds)
}

fn check_config_extraction_and_workflow_claims(
    root: &Path,
    config_kinds: &BTreeSet<String>,
) -> Result<()> {
    let scan_ast = read_parsed_file(root, "crates/rimz/src/trust/scan.rs")?;

    let extraction_keys: BTreeMap<&str, &[&str]> =
        CONFIG_KIND_EXTRACTION_KEYS.iter().copied().collect();
    let configured_kinds: BTreeSet<String> = extraction_keys
        .keys()
        .map(|kind| (*kind).to_owned())
        .collect();
    if configured_kinds != *config_kinds {
        bail!(
            "CONFIG_KIND_EXTRACTION_KEYS must match ItemKind::CONFIG_KINDS: expected {:?}, found {:?}",
            config_kinds,
            configured_kinds
        );
    }

    let extract_block = find_fn_block(&scan_ast, "extract_config_kind")
        .context("missing extract_config_kind in crates/rimz/src/trust/scan.rs")?;
    let extract_arms = collect_match_arm_pairs(extract_block, "ItemKind");
    let extracted_kinds: BTreeSet<String> = extract_arms.keys().cloned().collect();
    if extracted_kinds != *config_kinds {
        bail!(
            "crates/rimz/src/trust/scan.rs::extract_config_kind arms must match ItemKind::CONFIG_KINDS: expected {:?}, found {:?}",
            config_kinds,
            extracted_kinds
        );
    }
    for kind in config_kinds {
        let Some(arm) = extract_arms.get(kind) else {
            bail!(
                "crates/rimz/src/trust/scan.rs::extract_config_kind missing arm for ItemKind::{kind}"
            );
        };
        let Some(&required_keys) = extraction_keys.get(kind.as_str()) else {
            bail!("CONFIG_KIND_EXTRACTION_KEYS missing entry for ItemKind::{kind}");
        };
        for &key in required_keys {
            if !arm.literals.contains(key) {
                bail!(
                    "crates/rimz/src/trust/scan.rs::extract_config_kind arm ItemKind::{kind} must read `{key}`"
                );
            }
        }
    }

    let merge_env_block = find_fn_block(&scan_ast, "merge_agent_env_tables")
        .context("missing merge_agent_env_tables in crates/rimz/src/trust/scan.rs")?;
    let env_collected = collect_block(merge_env_block);
    for key in ["name", "env"] {
        if !env_collected.literals.contains(key) {
            bail!("crates/rimz/src/trust/scan.rs::merge_agent_env_tables must read `{key}`");
        }
    }

    let trust_ast = read_parsed_file(root, "crates/rimz/src/trust.rs")?;
    let workflows_ast = read_parsed_file(root, "crates/rimz/src/packs/workflows.rs")?;
    let trust_script = find_const_str(&trust_ast, "WORKFLOW_SCRIPT")
        .context("missing WORKFLOW_SCRIPT in crates/rimz/src/trust.rs")?;
    let pack_script = find_const_str(&workflows_ast, "SCRIPT")
        .context("missing SCRIPT in crates/rimz/src/packs/workflows.rs")?;
    if trust_script != pack_script {
        bail!(
            "workflow claim script constant drifted: trust.rs WORKFLOW_SCRIPT={trust_script:?} vs packs/workflows.rs SCRIPT={pack_script:?}"
        );
    }

    let probe_block = find_fn_block(&scan_ast, "probe_workflow_claim")
        .context("missing probe_workflow_claim in crates/rimz/src/trust/scan.rs")?;
    let probe_collected = collect_block(probe_block);
    if !probe_collected.path_tails.contains("workflow_spec_file")
        || !probe_collected.path_tails.contains("WORKFLOW_SCRIPT")
    {
        bail!(
            "crates/rimz/src/trust/scan.rs::probe_workflow_claim must check both workflow_spec_file and WORKFLOW_SCRIPT"
        );
    }

    let from_packs_block = find_fn_block(&workflows_ast, "from_packs")
        .context("missing InstalledWorkflows::from_packs in crates/rimz/src/packs/workflows.rs")?;
    let from_packs_collected = collect_block(from_packs_block);
    if !from_packs_collected
        .path_tails
        .contains("workflow_spec_file")
        || !from_packs_collected.path_tails.contains("SCRIPT")
    {
        bail!(
            "crates/rimz/src/packs/workflows.rs::InstalledWorkflows::from_packs must check both workflow_spec_file and SCRIPT"
        );
    }

    Ok(())
}

fn check_raw_repo_input_readers(root: &Path, files: &[PathBuf]) -> Result<()> {
    for &(rel, _) in RAW_REPO_INPUT_READERS {
        if !root.join(rel).is_file() {
            bail!("stale RAW_REPO_INPUT_READERS entry `{rel}` does not exist");
        }
    }

    let src_root = root.join("crates/rimz/src");
    let testkit_root = src_root.join("testkit");
    let allowlist: BTreeSet<PathBuf> = RAW_REPO_INPUT_READERS
        .iter()
        .map(|(rel, _)| root.join(rel))
        .collect();

    let needles = [
        concat!("project_config_value_with_", "roots("),
        concat!("project_config_", "text("),
        concat!("read_repo_config_", "text("),
        concat!("read_repo_config_", "value("),
        concat!(".join(\".rimz/", "config.toml\")"),
        concat!(".join(\".rimz/", "workflows\")"),
        concat!(".join(\".rimz/", "agents\")"),
        concat!(".join(\".rimz/", "subagents\")"),
        concat!(".join(\".rimz/", "teams\")"),
        concat!(".join(\".rimz/", "traits\")"),
        concat!(".join(\".rimz/", "skills\")"),
        concat!(" = \".rimz/", "config.toml\""),
        concat!(" = \".rimz/", "workflows\""),
    ];

    let mut violations = Vec::new();
    for path in files {
        if !path.starts_with(&src_root)
            || path.starts_with(&testkit_root)
            || path.extension().and_then(OsStr::to_str) != Some("rs")
            || is_test_source_path(root, path)
            || allowlist.contains(path)
        {
            continue;
        }
        let source =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let stripped = code_without_comments(&source);
        for (line_number, line) in lines_outside_inline_tests(&stripped) {
            if let Some(needle) = needles.iter().find(|needle| line.contains(*needle)) {
                violations.push(format!(
                    "{}:{line_number}: unallowlisted raw repo input read `{needle}`",
                    path.display()
                ));
            }
        }
    }

    if !violations.is_empty() {
        bail!(
            "repository config, definition, and workflow reads must stay in the trust-gated allowlist:\n{}",
            violations.join("\n")
        );
    }
    Ok(())
}

fn has_test_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path()
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "test")
    })
}

fn check_trust_coverage_tests(root: &Path) -> Result<()> {
    let tests_ast = read_parsed_file(root, "crates/rimz/src/trust/tests.rs")?;
    let mut found_all_kinds = false;
    let mut found_field_variations = false;

    for item in &tests_ast.items {
        let syn::Item::Fn(func) = item else {
            continue;
        };
        if !has_test_attr(&func.attrs) {
            continue;
        }
        let name = func.sig.ident.to_string();
        if name == "every_item_kind_enters_hash_drifts_on_edit_and_isolates_siblings" {
            let collected = collect_block(func.block.as_ref());
            if !collected
                .path_pairs
                .contains(&("ItemKind".to_owned(), "ALL".to_owned()))
            {
                bail!(
                    "every_item_kind_enters_hash_drifts_on_edit_and_isolates_siblings must iterate ItemKind::ALL"
                );
            }
            found_all_kinds = true;
        } else if name == "every_item_kind_and_field_variation_produces_distinct_digests" {
            found_field_variations = true;
        }
    }

    if !found_all_kinds {
        bail!(
            "crates/rimz/src/trust/tests.rs must keep #[test] every_item_kind_enters_hash_drifts_on_edit_and_isolates_siblings"
        );
    }
    if !found_field_variations {
        bail!(
            "crates/rimz/src/trust/tests.rs must keep #[test] every_item_kind_and_field_variation_produces_distinct_digests"
        );
    }
    Ok(())
}
