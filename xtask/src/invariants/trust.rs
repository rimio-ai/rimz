use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::{
    expr_attrs, impl_item_attrs, is_cfg_test_only, is_test_source_path, item_attrs, stmt_attrs,
};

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
        "crates/rimz/src/config/definitions/mod.rs",
        "repository .rimz/ containment and definition-file enumerator shared by trust::scan and definitions::project",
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
        "crates/rimz/src/room/judgment.rs",
        "room-entry warning path label for .rimz/config.toml; never reads the file",
    ),
];

const RAW_REPO_READER_FNS: &[&str] = &[
    "project_config_value_with_roots",
    "project_config_text",
    "read_repo_config_text",
    "read_repo_config_value",
    "repo_dot_rimz",
    "repo_definition_files",
];

const REPO_INPUT_SUBPATHS: &[&str] = &[
    "config.toml",
    "workflows",
    "agents",
    "subagents",
    "teams",
    "traits",
    "skills",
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

fn is_repo_input_subpath(segment: &str) -> bool {
    REPO_INPUT_SUBPATHS.iter().any(|sub| {
        segment == *sub
            || segment
                .strip_prefix(sub)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn is_repo_input_rel_path(segment: &str) -> bool {
    segment
        .strip_prefix(".rimz/")
        .is_some_and(is_repo_input_subpath)
}

fn string_lit(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Group(group) => string_lit(&group.expr),
        syn::Expr::Paren(paren) => string_lit(&paren.expr),
        syn::Expr::Reference(reference) => string_lit(&reference.expr),
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(lit),
            ..
        }) => Some(lit.value()),
        _ => None,
    }
}

fn expr_is_dot_rimz(expr: &syn::Expr, locals: &BTreeSet<String>) -> bool {
    match expr {
        syn::Expr::Group(group) => expr_is_dot_rimz(&group.expr, locals),
        syn::Expr::Paren(paren) => expr_is_dot_rimz(&paren.expr, locals),
        syn::Expr::Reference(reference) => expr_is_dot_rimz(&reference.expr, locals),
        syn::Expr::Try(try_expr) => expr_is_dot_rimz(&try_expr.expr, locals),
        syn::Expr::MethodCall(call) => {
            call.method == "join"
                && call.args.len() == 1
                && string_lit(&call.args[0]).as_deref() == Some(".rimz")
        }
        syn::Expr::Call(call) => {
            call.args.len() == 1
                && string_lit(&call.args[0]).as_deref() == Some(".rimz")
                && matches!(
                    call.func.as_ref(),
                    syn::Expr::Path(path)
                        if path
                            .path
                            .segments
                            .last()
                            .is_some_and(|seg| seg.ident == "new" || seg.ident == "from")
                )
        }
        syn::Expr::Path(path) => {
            path.qself.is_none()
                && path
                    .path
                    .get_ident()
                    .is_some_and(|ident| locals.contains(&ident.to_string()))
        }
        _ => false,
    }
}

fn pat_binding_ident(pat: &syn::Pat) -> Option<String> {
    match pat {
        syn::Pat::Ident(ident) => Some(ident.ident.to_string()),
        syn::Pat::Type(pat_type) => pat_binding_ident(&pat_type.pat),
        syn::Pat::Reference(pat_ref) => pat_binding_ident(&pat_ref.pat),
        syn::Pat::Paren(pat_paren) => pat_binding_ident(&pat_paren.pat),
        _ => None,
    }
}

fn trait_item_attrs(item: &syn::TraitItem) -> &[syn::Attribute] {
    match item {
        syn::TraitItem::Const(i) => &i.attrs,
        syn::TraitItem::Fn(i) => &i.attrs,
        syn::TraitItem::Type(i) => &i.attrs,
        syn::TraitItem::Macro(i) => &i.attrs,
        _ => &[],
    }
}

struct RawRepoInputVisitor<'a> {
    path: &'a Path,
    dot_rimz_locals: BTreeSet<String>,
    violations: Vec<String>,
}

impl RawRepoInputVisitor<'_> {
    fn record(&mut self, line: usize, detail: &str) {
        self.violations.push(format!(
            "{}:{line}: unallowlisted raw repo input read `{detail}`",
            self.path.display()
        ));
    }
}

impl<'ast> Visit<'ast> for RawRepoInputVisitor<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if is_cfg_test_only(item_attrs(item))
            || matches!(item, syn::Item::Mod(item_mod) if item_mod.ident == "tests" && item_mod.content.is_some())
        {
            return;
        }
        match item {
            syn::Item::Const(item_const) => {
                if let Some(lit) = string_lit(&item_const.expr)
                    && is_repo_input_rel_path(&lit)
                {
                    self.record(item_const.expr.span().start().line, &lit);
                }
            }
            syn::Item::Static(item_static) => {
                if let Some(lit) = string_lit(&item_static.expr)
                    && is_repo_input_rel_path(&lit)
                {
                    self.record(item_static.expr.span().start().line, &lit);
                }
            }
            _ => {}
        }
        visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if is_cfg_test_only(impl_item_attrs(item)) {
            return;
        }
        if let syn::ImplItem::Const(item_const) = item
            && let Some(lit) = string_lit(&item_const.expr)
            && is_repo_input_rel_path(&lit)
        {
            self.record(item_const.expr.span().start().line, &lit);
        }
        visit::visit_impl_item(self, item);
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        if is_cfg_test_only(trait_item_attrs(item)) {
            return;
        }
        if let syn::TraitItem::Const(item_const) = item
            && let Some((_, expr)) = &item_const.default
            && let Some(lit) = string_lit(expr)
            && is_repo_input_rel_path(&lit)
        {
            self.record(expr.span().start().line, &lit);
        }
        visit::visit_trait_item(self, item);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if let Ok(exprs) = mac.parse_body_with(
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
        ) {
            for expr in &exprs {
                self.visit_expr(expr);
            }
            return;
        }
        let compact: String = mac
            .tokens
            .to_string()
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        let line = mac.path.span().start().line;
        for name in RAW_REPO_READER_FNS {
            let needle = format!("{name}(");
            if compact.contains(&needle) {
                self.record(line, &needle);
            }
        }
        for sub in REPO_INPUT_SUBPATHS {
            for pattern in [
                format!(".join(\".rimz/{sub}\")"),
                format!(".push(\".rimz/{sub}\")"),
                format!(".join(\".rimz/{sub}/"),
                format!(".push(\".rimz/{sub}/"),
                format!("=\".rimz/{sub}\""),
                format!(".join(\".rimz\").join(\"{sub}\")"),
                format!(".join(\".rimz\").push(\"{sub}\")"),
            ] {
                if compact.contains(&pattern) {
                    self.record(line, &pattern);
                }
            }
        }
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        if is_cfg_test_only(stmt_attrs(stmt)) {
            return;
        }
        visit::visit_stmt(self, stmt);
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let saved = self.dot_rimz_locals.clone();
        visit::visit_block(self, block);
        self.dot_rimz_locals = saved;
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init
            && let Some(lit) = string_lit(&init.expr)
            && is_repo_input_rel_path(&lit)
        {
            self.record(init.expr.span().start().line, &lit);
        }
        visit::visit_local(self, local);
        if let Some(ident) = pat_binding_ident(&local.pat) {
            let binds_dot_rimz = local
                .init
                .as_ref()
                .is_some_and(|init| expr_is_dot_rimz(&init.expr, &self.dot_rimz_locals));
            if binds_dot_rimz {
                self.dot_rimz_locals.insert(ident);
            } else {
                self.dot_rimz_locals.remove(&ident);
            }
        }
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        if is_cfg_test_only(expr_attrs(expr)) {
            return;
        }
        visit::visit_expr(self, expr);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(expr_path) = call.func.as_ref()
            && let Some(last) = expr_path.path.segments.last()
        {
            let name = last.ident.to_string();
            if RAW_REPO_READER_FNS.contains(&name.as_str()) {
                self.record(last.ident.span().start().line, &format!("{name}("));
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let method = call.method.to_string();
        if RAW_REPO_READER_FNS.contains(&method.as_str()) {
            self.record(call.method.span().start().line, &format!("{method}("));
        } else if (method == "join" || method == "push")
            && call.args.len() == 1
            && let Some(segment) = string_lit(&call.args[0])
        {
            if is_repo_input_rel_path(&segment) {
                self.record(
                    call.method.span().start().line,
                    &format!(".{method}({segment:?})"),
                );
            } else if is_repo_input_subpath(&segment)
                && expr_is_dot_rimz(&call.receiver, &self.dot_rimz_locals)
            {
                self.record(
                    call.method.span().start().line,
                    &format!(".join(\".rimz\").{method}({segment:?})"),
                );
            }
        }
        visit::visit_expr_method_call(self, call);
    }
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
        let parsed =
            syn::parse_file(&source).with_context(|| format!("parsing {}", path.display()))?;
        let mut visitor = RawRepoInputVisitor {
            path,
            dot_rimz_locals: BTreeSet::new(),
            violations: Vec::new(),
        };
        visitor.visit_file(&parsed);
        violations.extend(visitor.violations);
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

pub(super) fn ensure_trust_review_surfaces_show_privilege(root: &Path) -> Result<()> {
    let trust_ast = read_parsed_file(root, "crates/rimz/src/trust.rs")?;
    let assemble_block = find_fn_block(&trust_ast, "assemble_report")
        .context("missing assemble_report in crates/rimz/src/trust.rs")?;
    let assemble_collected = collect_block(assemble_block);
    if !assemble_collected
        .path_tails
        .contains("attach_item_privileges")
    {
        bail!("crates/rimz/src/trust.rs::assemble_report must call attach_item_privileges");
    }

    let cli_trust_ast = read_parsed_file(root, "crates/rimz/src/cli/trust.rs")?;
    let item_json_fields = struct_field_names(&cli_trust_ast, "ItemReportJson")
        .context("crates/rimz/src/cli/trust.rs")?;
    for required in ["state", "diff", "privilege"] {
        if !item_json_fields.contains(required) {
            bail!("crates/rimz/src/cli/trust.rs::ItemReportJson must include `{required}` field");
        }
    }

    let json_report_block = find_fn_block(&cli_trust_ast, "print_json_report")
        .context("missing print_json_report in crates/rimz/src/cli/trust.rs")?;
    let json_struct_fields = collect_struct_literal_fields(json_report_block, "ItemReportJson");
    for required in ["state", "diff", "privilege"] {
        if !json_struct_fields.contains(required) {
            bail!(
                "crates/rimz/src/cli/trust.rs::print_json_report must populate ItemReportJson::{required}"
            );
        }
    }

    let render_items_block = find_fn_block(&cli_trust_ast, "render_items")
        .context("missing render_items in crates/rimz/src/cli/trust.rs")?;
    let render_items_collected = collect_block(render_items_block);
    for required in ["render_item_privilege", "render_item_diff"] {
        if !render_items_collected.path_tails.contains(required) {
            bail!("crates/rimz/src/cli/trust.rs::render_items must call {required}");
        }
    }

    for caller in ["print_project_report", "offer_inline_grant"] {
        let block = find_fn_block(&cli_trust_ast, caller)
            .with_context(|| format!("missing {caller} in crates/rimz/src/cli/trust.rs"))?;
        if !collect_block(block).path_tails.contains("render_items") {
            bail!("crates/rimz/src/cli/trust.rs::{caller} must render items via render_items");
        }
    }

    let room_ast = read_parsed_file(root, "crates/rimz/src/cli/room/mod.rs")?;
    let birth_block = find_fn_block(&room_ast, "write_project_trust_offer_to")
        .context("missing write_project_trust_offer_to in crates/rimz/src/cli/room/mod.rs")?;
    if !collect_block(birth_block)
        .path_tails
        .contains("render_items")
    {
        bail!(
            "crates/rimz/src/cli/room/mod.rs::write_project_trust_offer_to must render items via render_items"
        );
    }

    for (relative, test_name) in [
        (
            "crates/rimz/src/trust/tests.rs",
            "privilege_extraction_covers_agents_subagents_teams_traits_and_workflows",
        ),
        (
            "crates/rimz/src/trust/tests.rs",
            "privilege_extraction_covers_tasks_lsp_env_account_and_uncomputed_items",
        ),
        (
            "crates/rimz/src/cli/trust.rs",
            "item_rendering_displays_privilege_details_and_escapes_hostile_strings",
        ),
        (
            "crates/rimz/tests/integration/trust.rs",
            "trust_review_shows_privilege_in_human_and_json_without_refusing_or_leaking_env_values",
        ),
    ] {
        let ast = read_parsed_file(root, relative)?;
        if !file_contains_test(&ast, test_name) {
            bail!("{relative} must keep #[test] {test_name}");
        }
    }

    Ok(())
}

fn struct_field_names(parsed: &syn::File, struct_name: &str) -> Result<BTreeSet<String>> {
    for item in &parsed.items {
        if let syn::Item::Struct(item_struct) = item
            && item_struct.ident == struct_name
        {
            let mut fields = BTreeSet::new();
            if let syn::Fields::Named(named) = &item_struct.fields {
                for field in &named.named {
                    if let Some(ident) = &field.ident {
                        fields.insert(ident.to_string());
                    }
                }
            }
            return Ok(fields);
        }
    }
    bail!("missing struct `{struct_name}`")
}

fn collect_struct_literal_fields(block: &syn::Block, struct_name: &str) -> BTreeSet<String> {
    struct StructLiteralFinder<'a> {
        struct_name: &'a str,
        fields: BTreeSet<String>,
    }

    impl<'ast> Visit<'ast> for StructLiteralFinder<'_> {
        fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
            if expr
                .path
                .segments
                .last()
                .is_some_and(|seg| seg.ident == self.struct_name)
            {
                for field in &expr.fields {
                    if let syn::Member::Named(ident) = &field.member {
                        self.fields.insert(ident.to_string());
                    }
                }
            }
            visit::visit_expr_struct(self, expr);
        }
    }

    let mut finder = StructLiteralFinder {
        struct_name,
        fields: BTreeSet::new(),
    };
    finder.visit_block(block);
    finder.fields
}

fn file_contains_test(parsed: &syn::File, test_name: &str) -> bool {
    items_contain_test(&parsed.items, test_name)
}

fn items_contain_test(items: &[syn::Item], test_name: &str) -> bool {
    for item in items {
        match item {
            syn::Item::Fn(func) if func.sig.ident == test_name && has_test_attr(&func.attrs) => {
                return true;
            }
            syn::Item::Mod(item_mod) => {
                if let Some((_, nested)) = &item_mod.content
                    && items_contain_test(nested, test_name)
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}
