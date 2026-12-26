use super::*;

struct AliasUse {
    location: Location,
    alias: String,
}

struct Declared {
    uri: String,
    position: Position,
    alias: String,
    public: bool,
}

struct Candidate {
    uri: String,
    range: Range,
    end: usize,
    alias: String,
}

pub(super) fn references(
    entry: &Entry,
    uri: &str,
    position: Position,
    mut result: Value,
) -> std::result::Result<Value, QueryErr> {
    let uses = uses(entry, uri, position, &locations(result.clone())?)?;
    if let Value::Array(entries) = &mut result {
        entries.extend(uses.into_iter().map(|found| {
            json!({"uri": found.location.uri, "range": found.location.range, "alias": found.alias})
        }));
    }
    Ok(result)
}

pub(super) fn incoming_calls(
    entry: &Entry,
    uri: &str,
    position: Position,
) -> std::result::Result<Vec<Value>, QueryErr> {
    let references = request(
        entry,
        "textDocument/references",
        json!({
            "textDocument": {"uri": uri},
            "position": position,
            "context": {"includeDeclaration": true},
        }),
    )?;
    let uses = uses(entry, uri, position, &locations(references)?)?;
    let files: BTreeSet<_> = uses
        .iter()
        .map(|found| found.location.uri.as_str())
        .collect();
    let outlines: BTreeMap<_, _> = bounded_map(&files.into_iter().collect::<Vec<_>>(), |uri| {
        let outline = request(
            entry,
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": uri}}),
        )?;
        let nodes = match serde_json::from_value(outline) {
            Ok(Symbols::Tree(nodes)) => nodes,
            _ => Vec::new(),
        };
        Ok::<_, QueryErr>((*uri, nodes))
    })?
    .into_iter()
    .collect();
    let mut calls = BTreeMap::new();
    for found in &uses {
        let uri = found.location.uri.as_str();
        let Some(function) = outlines
            .get(uri)
            .and_then(|nodes| enclosing_function(nodes, found.location.range.start))
        else {
            continue;
        };
        calls
            .entry((
                DocumentKey::new(uri),
                function.selection_range.start,
                &found.alias,
            ))
            .or_insert_with(|| {
                let from = json!({
                    "name": function.name,
                    "kind": function.kind,
                    "uri": uri,
                    "range": function.range,
                    "selectionRange": function.selection_range,
                });
                (from, Vec::new())
            })
            .1
            .push(found.location.range);
    }
    Ok(calls
        .into_iter()
        .map(|((_, _, alias), (from, ranges))| {
            json!({"from": from, "fromRanges": ranges, "alias": alias})
        })
        .collect())
}

fn enclosing_function(nodes: &[DocumentSymbol], position: Position) -> Option<&DocumentSymbol> {
    let node = nodes.iter().find(|node| node.range.contains(position))?;
    enclosing_function(&node.children, position).or(matches!(node.kind, 6 | 12).then_some(node))
}

fn uses(
    entry: &Entry,
    uri: &str,
    position: Position,
    references: &[Location],
) -> std::result::Result<Vec<AliasUse>, QueryErr> {
    let mut sources = Sources::default();
    let mut declared: Vec<_> = references
        .iter()
        .filter_map(|reference| {
            let source = sources.get(&reference.uri)?;
            let end = source.offset(reference.range.end)?;
            declared_at(&reference.uri, source, end)
        })
        .collect();
    if declared.is_empty() {
        return Ok(Vec::new());
    }
    let definitions = |uri: &str, position: Position| {
        let params = json!({"textDocument": {"uri": uri}, "position": position});
        Ok::<_, QueryErr>(
            match reply(entry, "textDocument/definition", params, QUERY_WAIT_MS)? {
                Ok(result) => Ok(locations(result)?
                    .into_iter()
                    .map(|location| (DocumentKey::new(&location.uri), location.range.start))
                    .collect::<Vec<_>>()),
                Err(error) => Err(error),
            },
        )
    };
    let targets: BTreeSet<_> = definitions(uri, position)?
        .map_err(|error| LspErr::Protocol(error.to_string()))?
        .into_iter()
        .collect();
    let resolves = |uri: &str, position: Position| {
        Ok::<_, QueryErr>(definitions(uri, position)?.is_ok_and(|definitions| {
            definitions
                .iter()
                .any(|definition| targets.contains(definition))
        }))
    };
    let mut known: BTreeSet<_> = references
        .iter()
        .map(|reference| (DocumentKey::new(&reference.uri), reference.range.start))
        .collect();
    let mut searched = BTreeSet::new();
    let mut walked = BTreeMap::new();
    let mut uses = Vec::new();
    while !declared.is_empty() {
        known.extend(
            declared
                .iter()
                .map(|alias| (DocumentKey::new(&alias.uri), alias.position)),
        );
        let confirmed = bounded_map(&declared, |alias| resolves(&alias.uri, alias.position))?;
        let mut candidates = Vec::new();
        for alias in declared
            .iter()
            .zip(confirmed)
            .filter_map(|(alias, ok)| ok.then_some(alias))
        {
            let directory = scope(&entry.root, alias)?;
            if !searched.insert((alias.alias.clone(), directory.clone())) {
                continue;
            }
            let files = walked.entry(directory).or_insert_with_key(|directory| {
                let mut files = Vec::new();
                rust_files(directory, &mut files);
                files
            });
            let declaring = DocumentKey::new(&alias.uri);
            let files = std::iter::once(alias.uri.clone()).chain(
                files
                    .iter()
                    .filter_map(|file| url::Url::from_file_path(file).ok())
                    .map(|uri| uri.to_string())
                    .filter(|uri| DocumentKey::new(uri) != declaring),
            );
            for file in files {
                let Some(source) = sources.get(&file) else {
                    continue;
                };
                for at in identifier_offsets(&source.text, &alias.alias) {
                    let start = source.position(at);
                    if known.insert((DocumentKey::new(&file), start)) {
                        let end = at + alias.alias.len();
                        candidates.push(Candidate {
                            uri: file.clone(),
                            range: Range {
                                start,
                                end: source.position(end),
                            },
                            end,
                            alias: alias.alias.clone(),
                        });
                    }
                }
            }
        }
        let confirmed = bounded_map(&candidates, |candidate| {
            resolves(&candidate.uri, candidate.range.start)
        })?;
        declared = Vec::new();
        for (candidate, _) in candidates.into_iter().zip(confirmed).filter(|(_, ok)| *ok) {
            if let Some(source) = sources.get(&candidate.uri) {
                declared.extend(declared_at(&candidate.uri, source, candidate.end));
                if is_declared_name_in(source.masked(), candidate.end - candidate.alias.len()) {
                    continue;
                }
            }
            uses.push(AliasUse {
                location: Location {
                    uri: candidate.uri,
                    range: candidate.range,
                },
                alias: candidate.alias,
            });
        }
    }
    uses.sort_by(|a, b| {
        (DocumentKey::new(&a.location.uri), a.location.range.start)
            .cmp(&(DocumentKey::new(&b.location.uri), b.location.range.start))
    });
    Ok(uses)
}

fn declared_at(uri: &str, source: &Source, end: usize) -> Option<Declared> {
    let declaration = declaration_in(&source.text, source.masked(), end)?;
    Some(Declared {
        uri: uri.to_owned(),
        position: source.position(declaration.offset),
        alias: declaration.alias.to_owned(),
        public: declaration.public,
    })
}

fn scope(root: &Path, declared: &Declared) -> std::result::Result<PathBuf, QueryErr> {
    if declared.public {
        return Ok(root.to_owned());
    }
    let path = file_path(&declared.uri)?;
    Ok(path.parent().unwrap_or(Path::new("/")).to_owned())
}

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let (Ok(kind), name) = (entry.file_type(), entry.file_name()) else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            if name != "target"
                && !name.as_encoded_bytes().starts_with(b".")
                && !path.join(".git").exists()
            {
                rust_files(&path, files);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

#[derive(Default)]
struct Sources(BTreeMap<DocumentKey, Option<Source>>);

impl Sources {
    fn get(&mut self, uri: &str) -> Option<&Source> {
        self.0
            .entry(DocumentKey::new(uri))
            .or_insert_with(|| {
                let text = std::fs::read_to_string(file_path(uri).ok()?).ok()?;
                let lines = std::iter::once(0)
                    .chain(text.match_indices('\n').map(|(at, _)| at + 1))
                    .collect();
                Some(Source {
                    text,
                    masked: std::sync::OnceLock::new(),
                    lines,
                })
            })
            .as_ref()
    }
}

struct Source {
    text: String,
    masked: std::sync::OnceLock<String>,
    lines: Vec<usize>,
}

impl Source {
    fn masked(&self) -> &str {
        self.masked
            .get_or_init(|| mask_comments_and_strings(&self.text))
    }
    fn offset(&self, position: Position) -> Option<usize> {
        let start = *self.lines.get(position.line as usize)?;
        let line = &self.text[start..];
        let line = &line[..line.find('\n').unwrap_or(line.len())];
        let mut units = 0;
        for (at, character) in line.char_indices() {
            if units >= position.character {
                return Some(start + at);
            }
            units += character.len_utf16() as u32;
        }
        (units >= position.character).then_some(start + line.len())
    }

    fn position(&self, offset: usize) -> Position {
        let line = self.lines.partition_point(|start| *start <= offset) - 1;
        Position {
            line: line as u32,
            character: self.text[self.lines[line]..offset].encode_utf16().count() as u32,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Declaration<'a> {
    alias: &'a str,
    offset: usize,
    public: bool,
}

#[cfg(test)]
fn declaration(text: &str, end: usize) -> Option<Declaration<'_>> {
    let masked = mask_comments_and_strings(text);
    declaration_in(text, &masked, end)
}

fn declaration_in<'a>(text: &'a str, masked: &str, end: usize) -> Option<Declaration<'a>> {
    let name = masked[end..].trim_start().strip_prefix("as")?;
    if !name.starts_with(char::is_whitespace) {
        return None;
    }
    let name = name.trim_start();
    let alias_len = name.find(|c| !identifier_char(c)).unwrap_or(name.len());
    let offset = masked.len() - name.len();
    let alias = &text[offset..offset + alias_len];
    if alias == "_" || !is_identifier(alias) {
        return None;
    }
    let statement = &masked[..end];
    let statement = &statement[statement.rfind(';').map_or(0, |at| at + 1)..];
    let keyword = identifier_offsets(statement, "use").last()?;
    Some(Declaration {
        alias,
        offset,
        public: is_public(&statement[..keyword]),
    })
}

#[cfg(test)]
fn is_declared_name(text: &str, start: usize) -> bool {
    let masked = mask_comments_and_strings(text);
    is_declared_name_in(&masked, start)
}

fn is_declared_name_in(masked: &str, start: usize) -> bool {
    let Some(path) = masked[..start].trim_end().strip_suffix("as") else {
        return false;
    };
    if !path.ends_with(char::is_whitespace) {
        return false;
    }
    let statement = &path[path.rfind(';').map_or(0, |at| at + 1)..];
    identifier_offsets(statement, "use").next().is_some()
}

fn mask_comments_and_strings(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    let mask = |out: &mut [u8], range: std::ops::Range<usize>| {
        for byte in &mut out[range] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    while i < bytes.len() {
        if bytes[i..].starts_with(b"//") {
            let start = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            mask(&mut out, start..i);
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let start = i;
            let mut depth = 1_usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            mask(&mut out, start..i);
            continue;
        }
        if bytes[i] == b'r'
            && let Some(end) = raw_string_end(text, i)
        {
            mask(&mut out, i..end);
            i = end;
            continue;
        }
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            mask(&mut out, start..i);
            continue;
        }
        if bytes[i] == b'\''
            && let Some(end) = char_literal_end(text, i)
        {
            mask(&mut out, i..end);
            i = end;
            continue;
        }
        i += 1;
    }
    // Replacing comment and literal spans with ASCII spaces preserves UTF-8 boundaries.
    String::from_utf8(out).expect("masked source stays valid UTF-8")
}

fn raw_string_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let prefix_start = match &bytes[..start] {
        [.., b'b' | b'c'] => start - 1,
        _ => start,
    };
    if text[..prefix_start]
        .chars()
        .next_back()
        .is_some_and(identifier_char)
    {
        return None;
    }
    let mut hashes = 0;
    let mut i = start + 1;
    while i < bytes.len() && bytes[i] == b'#' {
        hashes += 1;
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"'
            && bytes[i + 1..].len() >= hashes
            && bytes[i + 1..i + 1 + hashes]
                .iter()
                .all(|byte| *byte == b'#')
        {
            return Some(i + 1 + hashes);
        }
        i += 1;
    }
    Some(bytes.len())
}

fn char_literal_end(text: &str, start: usize) -> Option<usize> {
    let rest = &text[start + 1..];
    if let Some(after_slash) = rest.strip_prefix('\\') {
        let mut chars = after_slash.chars();
        let escaped = chars.next()?;
        if escaped == '\n' {
            return None;
        }
        let mut offset = start + 2 + escaped.len_utf8();
        for ch in chars {
            if ch == '\'' {
                return Some(offset + 1);
            }
            if ch == '\n' || offset - start > 16 {
                return None;
            }
            offset += ch.len_utf8();
        }
        return None;
    }
    let mut chars = rest.chars();
    let ch = chars.next()?;
    if ch == '\'' || ch == '\n' {
        return None;
    }
    (chars.next() == Some('\'')).then_some(start + 1 + ch.len_utf8() + 1)
}

fn is_public(before: &str) -> bool {
    let before = before.trim_end();
    let before = match before.strip_suffix(')') {
        Some(rest) => match rest.rfind('(') {
            Some(open) => rest[..open].trim_end(),
            None => return false,
        },
        None => before,
    };
    before
        .strip_suffix("pub")
        .is_some_and(|rest| !rest.chars().next_back().is_some_and(identifier_char))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_use_path_followed_by_as_declares_an_alias_and_a_cast_or_underscore_none() {
        let cases = [
            "use crate::m::target as renamed;",
            "pub use m::target as reexported;",
            "#[doc(hidden)]\npub(in crate::a) use m::{other, target as t};",
            "pub(crate) use m::target\n    as wrapped;",
            "fn f() {}\nuse m::target as local;",
            "use m::target as _;",
            "use m::target;",
            "use a::b;\nfn f() -> usize {\n    target as usize\n}",
            "use m::target as;",
            "spub use m::target as hidden;",
        ];
        let found: Vec<_> = cases
            .iter()
            .map(|text| {
                let end = text.find("target").unwrap() + "target".len();
                declaration(text, end).map(|found| {
                    (
                        found.alias,
                        found.public,
                        text[found.offset..].starts_with(found.alias),
                    )
                })
            })
            .collect();
        assert_eq!(
            found,
            [
                Some(("renamed", false, true)),
                Some(("reexported", true, true)),
                Some(("t", true, true)),
                Some(("wrapped", true, true)),
                Some(("local", false, true)),
                None,
                None,
                None,
                None,
                Some(("hidden", false, true)),
            ]
        );
    }

    #[test]
    fn alias_detection_ignores_comments_and_strings() {
        let cast_after_comment = concat!(
            "use m::Target as Alias;\n",
            "fn f(x: i32) {\n",
            "    // use the narrow type\n",
            "    let _ = x as Alias;\n",
            "}\n",
        );
        let cast_alias = cast_after_comment.rfind("Alias").unwrap();
        assert!(
            !is_declared_name(cast_after_comment, cast_alias),
            "comment containing `use` must not classify cast as declaration"
        );

        let cast_after_string = concat!(
            "use m::Target as Alias;\n",
            "fn f(x: i32) {\n",
            "    let _ = (\"use\", x as Alias);\n",
            "}\n",
        );
        let cast_alias = cast_after_string.rfind("Alias").unwrap();
        assert!(
            !is_declared_name(cast_after_string, cast_alias),
            "string containing `use` must not classify cast as declaration"
        );

        let use_with_semicolon_comment = "use m::{ /* a; b */ Target as Alias };";
        let end = use_with_semicolon_comment.find("Target").unwrap() + "Target".len();
        assert_eq!(
            declaration(use_with_semicolon_comment, end),
            Some(Declaration {
                alias: "Alias",
                offset: use_with_semicolon_comment.find("Alias").unwrap(),
                public: false,
            })
        );

        let nested_comment = "pub use m::{ /* outer /* ; */ ; */ Target /* c */ as Alias };";
        let end = nested_comment.find("Target").unwrap() + "Target".len();
        assert_eq!(
            declaration(nested_comment, end),
            Some(Declaration {
                alias: "Alias",
                offset: nested_comment.find("Alias").unwrap(),
                public: true,
            })
        );

        let raw_string_with_use = concat!(
            "use m::Target as Alias;\n",
            "fn f<'a>(x: i32) {\n",
            "    let _ = (r#\"use\"#, ';', x as Alias);\n",
            "}\n",
        );
        let cast_alias = raw_string_with_use.rfind("Alias").unwrap();
        assert!(!is_declared_name(raw_string_with_use, cast_alias));
    }
}
