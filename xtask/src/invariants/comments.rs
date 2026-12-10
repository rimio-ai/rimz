use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, Field, ImplItem, Item, Meta, Path as SynPath, Stmt, Token, TraitItem};

use super::{
    PANE_CAPTURE_MARKERS, PANE_CAPTURE_NEEDLE, for_each_comment, line_calls_pane_primitive,
};
use crate::source_files::is_test_file;

const AREA_DIR_RELATIVE: &str = ".config/comment-cleanup";
const MAX_REPORTED_SITES: usize = 25;
const SCOPE_TREES: &[&str] = &[
    "crates/rimz/src",
    "crates/rimz/tests",
    "crates/rimz-presence-zellij",
    "xtask",
];
const RENDERED_DERIVE_NAMES: &[&str] = &["Parser", "Args", "Subcommand", "ValueEnum", "JsonSchema"];

pub(super) fn ensure_no_disallowed_comments(root: &Path, files: &[PathBuf]) -> Result<()> {
    let mut in_scope: Vec<(PathBuf, &Path)> = files
        .iter()
        .filter_map(|path| {
            let relative = path.strip_prefix(root).ok()?;
            (relative.extension().and_then(OsStr::to_str) == Some("rs")
                && SCOPE_TREES.iter().any(|tree| relative.starts_with(tree)))
            .then(|| (relative.to_path_buf(), path.as_path()))
        })
        .collect();
    in_scope.sort_by(|left, right| left.0.cmp(&right.0));

    let skipped = load_skipped_files(root, &in_scope)?;
    let mut violations = Vec::new();

    for (relative, full_path) in &in_scope {
        if skipped.contains(relative) {
            continue;
        }
        let source = fs::read_to_string(full_path)
            .with_context(|| format!("reading {} for comment check", relative.display()))?;
        for line in disallowed_comment_lines(relative, &source)? {
            violations.push(format!("{}:{line}", relative.display()));
        }
    }

    if violations.is_empty() {
        return Ok(());
    }

    let count = violations.len();
    let shown = violations
        .iter()
        .take(MAX_REPORTED_SITES)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let more = if count > MAX_REPORTED_SITES {
        format!("\n... and {} more", count - MAX_REPORTED_SITES)
    } else {
        String::new()
    };
    bail!(
        "{count} disallowed Rust comment(s) outside {AREA_DIR_RELATIVE}/; move each fact to its \
         owning home (code, test, docs/internals/, or docs/externals/) or delete it; see \
         AGENTS.md \"Where knowledge lives\"\n{shown}{more}"
    )
}

struct AreaEntry {
    area_file: String,
    line: usize,
    raw: String,
}

fn load_skipped_files(root: &Path, in_scope: &[(PathBuf, &Path)]) -> Result<HashSet<PathBuf>> {
    let dir = root.join(AREA_DIR_RELATIVE);
    let read_dir = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(err) => return Err(err).with_context(|| format!("reading {}", dir.display())),
    };

    let mut area_files = Vec::new();
    for entry in read_dir {
        let entry = entry.with_context(|| format!("reading entry in {}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        area_files.push((format!("{AREA_DIR_RELATIVE}/{name}"), entry.path()));
    }
    area_files.sort_by(|left, right| left.0.cmp(&right.0));

    let mut errors = Vec::new();
    let mut entries = Vec::new();
    let mut by_path: HashMap<PathBuf, Vec<usize>> = HashMap::new();
    for (display, path) in &area_files {
        let text = fs::read_to_string(path).with_context(|| format!("reading {display}"))?;
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            errors.push(format!(
                "{display}: area file has no lines; delete it once the area is cleaned"
            ));
            continue;
        }
        for (idx, line) in lines.iter().enumerate() {
            let entry_idx = entries.len();
            entries.push(AreaEntry {
                area_file: display.clone(),
                line: idx + 1,
                raw: (*line).to_owned(),
            });
            by_path
                .entry(PathBuf::from(line))
                .or_default()
                .push(entry_idx);
        }
    }

    let mut hit_counts = vec![0usize; entries.len()];
    let mut skipped = HashSet::new();
    let mut recorded_overlaps: HashSet<(usize, usize)> = HashSet::new();

    for (relative, _) in in_scope {
        let mut covering = Vec::new();
        for ancestor in relative.ancestors() {
            if ancestor.as_os_str().is_empty() {
                break;
            }
            if let Some(indices) = by_path.get(ancestor) {
                covering.extend_from_slice(indices);
            }
        }
        if covering.is_empty() {
            continue;
        }
        covering.sort_unstable();
        for &entry_idx in &covering {
            hit_counts[entry_idx] += 1;
        }
        skipped.insert(relative.clone());
        let first_idx = covering[0];
        for &dup_idx in &covering[1..] {
            if recorded_overlaps.insert((first_idx, dup_idx)) {
                let first = &entries[first_idx];
                let dup = &entries[dup_idx];
                errors.push(format!(
                    "{}:{}: path `{}` overlaps {}:{} on {}",
                    dup.area_file,
                    dup.line,
                    dup.raw,
                    first.area_file,
                    first.line,
                    relative.display()
                ));
            }
        }
    }

    for (idx, entry) in entries.iter().enumerate() {
        if hit_counts[idx] == 0 {
            errors.push(format!(
                "{}:{}: path `{}` covers no tracked in-scope Rust file",
                entry.area_file, entry.line, entry.raw
            ));
        }
    }

    if !errors.is_empty() {
        bail!(
            "invalid {AREA_DIR_RELATIVE}/ area entries ({} error(s)):\n{}",
            errors.len(),
            errors.join("\n")
        );
    }

    Ok(skipped)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    OuterDoc,
    PlainLine,
    Other,
}

struct CommentToken<'a> {
    start_line: usize,
    end_line: usize,
    raw: &'a str,
    kind: TokenKind,
    has_code_before: bool,
}

#[derive(Clone, Copy)]
enum Decision {
    Admitted,
    Rejected,
    RenderedDoc(usize),
    PanicNote(usize),
    Safety(usize),
}

fn disallowed_comment_lines(relative: &Path, source: &str) -> Result<Vec<usize>> {
    let tokens = collect_comments(source);
    if tokens.is_empty() {
        return Ok(Vec::new());
    }

    let lines: Vec<&str> = source.lines().collect();
    let file_is_test = is_test_file(relative) || relative.starts_with("crates/rimz/tests");
    let has_derive_name = RENDERED_DERIVE_NAMES
        .iter()
        .any(|name| source.contains(name));
    let has_unsafe = source.contains("unsafe");
    let has_panic = !file_is_test
        && (source.contains("unwrap")
            || source.contains("expect")
            || source.contains("panic")
            || source.contains("unreachable"));

    let mut decisions = vec![Decision::Rejected; tokens.len()];
    let mut needs_syn = false;
    let mut idx = 0;
    while idx < tokens.len() {
        let token = &tokens[idx];
        match token.kind {
            TokenKind::OuterDoc => {
                if has_derive_name {
                    decisions[idx] = Decision::RenderedDoc(token.start_line);
                    needs_syn = true;
                }
                idx += 1;
            }
            TokenKind::PlainLine if token.raw[2..].trim_start().starts_with("SAFETY:") => {
                let mut end_idx = idx;
                if !token.has_code_before {
                    while end_idx + 1 < tokens.len()
                        && tokens[end_idx + 1].kind == TokenKind::PlainLine
                        && !tokens[end_idx + 1].has_code_before
                        && tokens[end_idx + 1].start_line == tokens[end_idx].start_line + 1
                    {
                        end_idx += 1;
                    }
                }
                if has_unsafe {
                    let target_line = if token.has_code_before {
                        token.start_line
                    } else {
                        tokens[end_idx].start_line + 1
                    };
                    for slot in &mut decisions[idx..=end_idx] {
                        *slot = Decision::Safety(target_line);
                    }
                    needs_syn = true;
                }
                idx = end_idx + 1;
            }
            TokenKind::PlainLine => {
                if !token.has_code_before
                    && is_pane_capture_marker(relative, token.raw, lines.get(token.start_line))
                {
                    decisions[idx] = Decision::Admitted;
                } else if has_panic && !has_adjacent_comment(&tokens, idx) {
                    let target_line = if token.has_code_before {
                        token.start_line
                    } else {
                        token.start_line + 1
                    };
                    decisions[idx] = Decision::PanicNote(target_line);
                    needs_syn = true;
                }
                idx += 1;
            }
            TokenKind::Other => {
                idx += 1;
            }
        }
    }

    if !needs_syn {
        return Ok(tokens
            .iter()
            .zip(decisions)
            .filter_map(|(token, decision)| {
                matches!(decision, Decision::Rejected).then_some(token.start_line)
            })
            .collect());
    }

    let parsed = syn::parse_file(source)
        .with_context(|| format!("parsing {} for comment check", relative.display()))?;
    let mut facts = SyntaxFacts::default();
    facts.visit_file(&parsed);

    let mut violations = Vec::new();
    for (token, decision) in tokens.iter().zip(decisions) {
        let allowed = match decision {
            Decision::Admitted => true,
            Decision::Rejected => false,
            Decision::RenderedDoc(line) => facts.allowed_doc_lines.contains(&line),
            Decision::PanicNote(target) => facts.panic_target_lines.contains(&target),
            Decision::Safety(target) => facts.unsafe_target_lines.contains(&target),
        };
        if !allowed {
            violations.push(token.start_line);
        }
    }
    Ok(violations)
}

fn collect_comments(source: &str) -> Vec<CommentToken<'_>> {
    let mut tokens = Vec::new();
    let mut cursor = 0;
    let mut line = 1;
    let mut line_has_code = false;
    for_each_comment(source, |start, end| {
        for byte in &source.as_bytes()[cursor..start] {
            if *byte == b'\n' {
                line += 1;
                line_has_code = false;
            } else if !byte.is_ascii_whitespace() {
                line_has_code = true;
            }
        }
        let start_line = line;
        let raw = source[start..end].trim_end_matches('\r');
        let newlines = raw.bytes().filter(|byte| *byte == b'\n').count();
        let end_line = start_line + newlines;
        tokens.push(CommentToken {
            start_line,
            end_line,
            raw,
            kind: classify_token(raw),
            has_code_before: line_has_code,
        });
        line = end_line;
        if newlines > 0 {
            line_has_code = false;
        }
        cursor = end;
    });
    tokens
}

fn classify_token(raw: &str) -> TokenKind {
    if !raw.starts_with("//") || raw.starts_with("//!") || raw.starts_with("////") {
        TokenKind::Other
    } else if raw.starts_with("///") {
        TokenKind::OuterDoc
    } else {
        TokenKind::PlainLine
    }
}

fn is_pane_capture_marker(relative: &Path, raw: &str, next_line: Option<&&str>) -> bool {
    let Some(next) = next_line else {
        return false;
    };
    let trimmed = raw.trim();
    PANE_CAPTURE_MARKERS
        .iter()
        .any(|allowed| relative == Path::new(allowed.relative_path) && trimmed == allowed.marker)
        && line_calls_pane_primitive(next, PANE_CAPTURE_NEEDLE)
}

fn has_adjacent_comment(tokens: &[CommentToken<'_>], idx: usize) -> bool {
    let current = &tokens[idx];
    let line = current.start_line;
    let conflicts = |earlier: &CommentToken<'_>, later: &CommentToken<'_>| {
        earlier.end_line >= later.start_line
            || (!earlier.has_code_before && earlier.end_line + 1 == later.start_line)
    };
    let mut prev = idx;
    while prev > 0 {
        prev -= 1;
        if tokens[prev].end_line + 1 < line {
            break;
        }
        if conflicts(&tokens[prev], current) {
            return true;
        }
    }
    for other in &tokens[idx + 1..] {
        if other.start_line > line + 1 {
            break;
        }
        if conflicts(current, other) {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct SyntaxFacts {
    allowed_doc_lines: HashSet<usize>,
    panic_target_lines: HashSet<usize>,
    unsafe_target_lines: HashSet<usize>,
    anchor_stack: Vec<usize>,
    in_test_code: bool,
}

impl SyntaxFacts {
    fn with_anchor(&mut self, line: usize, visit_children: impl FnOnce(&mut Self)) {
        self.anchor_stack.push(line);
        visit_children(self);
        self.anchor_stack.pop();
    }

    fn with_test_scope(&mut self, attrs: &[Attribute], visit_children: impl FnOnce(&mut Self)) {
        let previous = self.in_test_code;
        self.in_test_code |= is_test_only(attrs);
        visit_children(self);
        self.in_test_code = previous;
    }

    fn record_panic_anchor(&mut self, line: usize) {
        self.panic_target_lines.insert(line);
        if let Some(&anchor) = self.anchor_stack.last() {
            self.panic_target_lines.insert(anchor);
        }
    }

    fn record_unsafe_anchor(&mut self, line: usize) {
        self.unsafe_target_lines.insert(line);
        if let Some(&anchor) = self.anchor_stack.last() {
            self.unsafe_target_lines.insert(anchor);
        }
    }

    fn scan_macro_tokens(&mut self, stream: &TokenStream) -> (bool, bool) {
        let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
        let mut has_panic = false;
        let mut has_unsafe = false;
        for idx in 0..trees.len() {
            match &trees[idx] {
                TokenTree::Punct(punct) if !self.in_test_code && punct.as_char() == '.' => {
                    if let (Some(TokenTree::Ident(method)), Some(TokenTree::Group(args))) =
                        (trees.get(idx + 1), trees.get(idx + 2))
                        && args.delimiter() == Delimiter::Parenthesis
                        && ((method == "unwrap" && args.stream().is_empty())
                            || (method == "expect" && !args.stream().is_empty()))
                    {
                        self.panic_target_lines.insert(method.span().start().line);
                        has_panic = true;
                    }
                }
                TokenTree::Ident(ident) if ident == "unsafe" => {
                    self.unsafe_target_lines.insert(ident.span().start().line);
                    has_unsafe = true;
                }
                TokenTree::Ident(ident)
                    if !self.in_test_code && (ident == "panic" || ident == "unreachable") =>
                {
                    if let Some(TokenTree::Punct(bang)) = trees.get(idx + 1)
                        && bang.as_char() == '!'
                    {
                        self.panic_target_lines.insert(ident.span().start().line);
                        has_panic = true;
                    }
                }
                TokenTree::Group(group) => {
                    let (p, u) = self.scan_macro_tokens(&group.stream());
                    has_panic |= p;
                    has_unsafe |= u;
                }
                _ => {}
            }
        }
        (has_panic, has_unsafe)
    }
}

#[derive(Default, Clone, Copy)]
struct RenderedDerives {
    parser: bool,
    args: bool,
    subcommand: bool,
    value_enum: bool,
    json_schema: bool,
}

impl RenderedDerives {
    fn from_attrs(attrs: &[Attribute]) -> Self {
        let mut derives = Self::default();
        for attr in attrs {
            if !attr.path().is_ident("derive") {
                continue;
            }
            let Ok(paths) =
                attr.parse_args_with(Punctuated::<SynPath, Token![,]>::parse_terminated)
            else {
                continue;
            };
            for path in paths {
                let Some(last) = path.segments.last() else {
                    continue;
                };
                match last.ident.to_string().as_str() {
                    "Parser" => derives.parser = true,
                    "Args" => derives.args = true,
                    "Subcommand" => derives.subcommand = true,
                    "ValueEnum" => derives.value_enum = true,
                    "JsonSchema" => derives.json_schema = true,
                    _ => {}
                }
            }
        }
        derives
    }

    fn has_any(self) -> bool {
        self.parser || self.args || self.subcommand || self.value_enum || self.json_schema
    }

    fn container_docs_render(self) -> bool {
        self.parser || self.args || self.subcommand || self.json_schema
    }
}

impl<'ast> Visit<'ast> for SyntaxFacts {
    fn visit_item(&mut self, item: &'ast Item) {
        self.with_anchor(item.span().start().line, |this| {
            visit::visit_item(this, item);
        });
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.with_test_scope(&item.attrs, |this| visit::visit_item_mod(this, item));
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.with_test_scope(&item.attrs, |this| visit::visit_item_fn(this, item));
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        let derives = RenderedDerives::from_attrs(&item.attrs);
        if derives.has_any() {
            if derives.container_docs_render() {
                record_outer_doc_lines(&item.attrs, &mut self.allowed_doc_lines);
            }
            for field in &item.fields {
                if field_docs_render(derives, field) {
                    record_outer_doc_lines(&field.attrs, &mut self.allowed_doc_lines);
                }
            }
        }
        visit::visit_item_struct(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        let derives = RenderedDerives::from_attrs(&item.attrs);
        if derives.has_any() {
            if derives.container_docs_render() {
                record_outer_doc_lines(&item.attrs, &mut self.allowed_doc_lines);
            }
            for variant in &item.variants {
                if variant_docs_render(derives, variant) {
                    record_outer_doc_lines(&variant.attrs, &mut self.allowed_doc_lines);
                }
                let variant_fields_render = derives.json_schema
                    || ((derives.subcommand || derives.parser)
                        && matches!(variant.fields, syn::Fields::Named(_))
                        && !has_clap_kind_attr(
                            &variant.attrs,
                            &["flatten", "skip", "external_subcommand", "subcommand"],
                        ));
                if variant_fields_render {
                    for field in &variant.fields {
                        if field_docs_render(derives, field) {
                            record_outer_doc_lines(&field.attrs, &mut self.allowed_doc_lines);
                        }
                    }
                }
            }
        }
        visit::visit_item_enum(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if let Some(unsafety) = item.unsafety {
            self.record_unsafe_anchor(unsafety.span.start().line);
        }
        self.with_test_scope(&item.attrs, |this| visit::visit_item_impl(this, item));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.with_test_scope(&item.attrs, |this| visit::visit_impl_item_fn(this, item));
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.with_test_scope(&item.attrs, |this| visit::visit_trait_item_fn(this, item));
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.with_test_scope(&item.attrs, |this| visit::visit_item_const(this, item));
    }

    fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
        self.with_test_scope(&item.attrs, |this| visit::visit_item_static(this, item));
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        if let Some(unsafety) = item.unsafety {
            self.record_unsafe_anchor(unsafety.span.start().line);
        }
        visit::visit_item_trait(self, item);
    }

    fn visit_item_foreign_mod(&mut self, item: &'ast syn::ItemForeignMod) {
        if let Some(unsafety) = item.unsafety {
            self.record_unsafe_anchor(unsafety.span.start().line);
        }
        visit::visit_item_foreign_mod(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        self.with_anchor(item.span().start().line, |this| {
            visit::visit_impl_item(this, item);
        });
    }

    fn visit_trait_item(&mut self, item: &'ast TraitItem) {
        self.with_anchor(item.span().start().line, |this| {
            visit::visit_trait_item(this, item);
        });
    }

    fn visit_signature(&mut self, sig: &'ast syn::Signature) {
        if let syn::Safety::Unsafe(unsafety) = sig.safety {
            self.record_unsafe_anchor(unsafety.span.start().line);
        }
        visit::visit_signature(self, sig);
    }

    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        if matches!(attr.style, syn::AttrStyle::Outer) && attr.path().is_ident("unsafe") {
            self.record_unsafe_anchor(attr.span().start().line);
        }
    }

    fn visit_stmt(&mut self, stmt: &'ast Stmt) {
        self.with_anchor(stmt.span().start().line, |this| {
            visit::visit_stmt(this, stmt);
        });
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.with_anchor(arm.span().start().line, |this| {
            visit::visit_arm(this, arm);
        });
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::Unsafe(unsafe_expr) => {
                self.unsafe_target_lines
                    .insert(unsafe_expr.span().start().line);
                self.record_unsafe_anchor(unsafe_expr.unsafe_token.span.start().line);
            }
            Expr::MethodCall(call) if !self.in_test_code && is_panic_method(call) => {
                self.panic_target_lines.insert(call.span().start().line);
                self.record_panic_anchor(call.method.span().start().line);
            }
            _ => {}
        }
        visit::visit_expr(self, expr);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac.path.is_ident("macro_rules") {
            return;
        }
        let line = mac.path.span().start().line;
        let (token_panic, token_unsafe) = self.scan_macro_tokens(&mac.tokens);
        if !self.in_test_code && (is_panic_macro(mac) || token_panic) {
            self.record_panic_anchor(line);
        }
        if token_unsafe {
            self.record_unsafe_anchor(line);
        }
    }
}

fn field_docs_render(derives: RenderedDerives, field: &Field) -> bool {
    if derives.json_schema {
        return true;
    }
    if !(derives.parser || derives.args || derives.subcommand) {
        return false;
    }
    !has_clap_kind_attr(
        &field.attrs,
        &["flatten", "subcommand", "skip", "from_global"],
    )
}

fn variant_docs_render(derives: RenderedDerives, variant: &syn::Variant) -> bool {
    if derives.json_schema {
        return true;
    }
    if derives.subcommand || derives.parser {
        return !has_clap_kind_attr(&variant.attrs, &["flatten", "skip", "external_subcommand"]);
    }
    if derives.value_enum {
        return !has_clap_kind_attr(&variant.attrs, &["skip"]);
    }
    false
}

fn has_clap_kind_attr(attrs: &[Attribute], names: &[&str]) -> bool {
    attrs.iter().any(|attr| {
        let is_clap_attr = attr.path().is_ident("arg")
            || attr.path().is_ident("command")
            || attr.path().is_ident("value")
            || attr.path().is_ident("clap");
        if !is_clap_attr {
            return false;
        }
        let Ok(metas) = attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
        else {
            return false;
        };
        metas.iter().any(|meta| match meta {
            Meta::Path(path) => names.iter().any(|name| path.is_ident(name)),
            Meta::NameValue(nv) => nv.path.is_ident("skip") && names.contains(&"skip"),
            Meta::List(_) => false,
        })
    })
}

fn record_outer_doc_lines(attrs: &[Attribute], out: &mut HashSet<usize>) {
    for attr in attrs {
        if matches!(attr.style, syn::AttrStyle::Outer) && attr.path().is_ident("doc") {
            out.insert(attr.span().start().line);
        }
    }
}

fn is_test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let path = attr.path();
        path.segments.last().is_some_and(|seg| seg.ident == "test")
            || (path.is_ident("cfg")
                && attr
                    .parse_args::<Meta>()
                    .ok()
                    .is_some_and(|meta| meta_is_cfg_test(&meta)))
    })
}

fn meta_is_cfg_test(meta: &Meta) -> bool {
    match meta {
        Meta::Path(path) => path.is_ident("test"),
        Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .ok()
            .is_some_and(|items| items.iter().any(meta_is_cfg_test)),
        _ => false,
    }
}

fn is_panic_method(call: &syn::ExprMethodCall) -> bool {
    (call.method == "unwrap" && call.args.is_empty())
        || (call.method == "expect" && call.args.len() == 1)
}

fn is_panic_macro(mac: &syn::Macro) -> bool {
    mac.path
        .segments
        .last()
        .is_some_and(|seg| seg.ident == "panic" || seg.ident == "unreachable")
}
