//! Complete unique short paths or paths one file's outline singles out, and
//! refresh uniquely resolved hints, using offsets into the original notes.

use super::*;

#[derive(Debug, Serialize)]
pub(super) struct Fix {
    pub(super) line: usize,
    pub(super) before: String,
    pub(super) after: String,
}

pub(super) fn rewrite(
    source: &str,
    context: &mut Context<'_>,
) -> Result<(String, Vec<Fix>), query::QueryErr> {
    let mut edits = Vec::new();
    let mut fixes = Vec::new();
    for mut anchor in extract(source) {
        let before = anchor.text.clone();
        let mut changed = false;
        if let Some((range, full)) = defining_file(context, &anchor)? {
            let shift = |at: usize| at - anchor.path.len() + full.len();
            anchor.text.replace_range(..anchor.path.len(), &full);
            anchor.hint_text = anchor
                .hint_text
                .map(|hint| shift(hint.start)..shift(hint.end));
            anchor.path = full.clone();
            edits.push((range, full));
            changed = true;
        }
        let line = anchor.line;
        let mut after = anchor.text.clone();
        if let Some((range, replacement, text)) = hint_edit(source, context, anchor)? {
            edits.push((range, replacement));
            after = text;
            changed = true;
        }
        if changed {
            fixes.push(Fix {
                line,
                before,
                after,
            });
        }
    }
    let mut updated = source.to_owned();
    for (range, replacement) in edits.into_iter().rev() {
        updated.replace_range(range, &replacement);
    }
    Ok((updated, fixes))
}

/// The source range of an anchor's short path and the checkout file it
/// completes to. A unique suffix needs no outline or editor check. Several
/// matches require a symbol in exactly one outline and no unsaved candidates;
/// a hint never chooses between defining files. A file whose whole path no
/// anchor can spell is never completed.
fn defining_file(
    context: &mut Context<'_>,
    anchor: &Anchor,
) -> Result<Option<(std::ops::Range<usize>, String)>, query::QueryErr> {
    let Some(range) = &anchor.path_source else {
        return Ok(None);
    };
    let PathMatch::Suffix(candidates) = resolve(&context.query.root, &context.files, &anchor.path)
    else {
        return Ok(None);
    };
    if let [path] = candidates.as_slice() {
        return Ok(anchor_path(path).map(|full| (range.clone(), full.to_owned())));
    }
    let Some(chain) = &anchor.symbol else {
        return Ok(None);
    };
    let mut defining = None;
    for path in candidates {
        let Some(file) = context.outline(&path)? else {
            return Ok(None);
        };
        if file.dirty {
            return Ok(None);
        }
        if !symbol_hits(&file.nodes, chain).is_empty() && defining.replace(path).is_some() {
            return Ok(None);
        }
    }
    let Some(path) = defining else {
        return Ok(None);
    };
    Ok(anchor_path(&path).map(|full| (range.clone(), full.to_owned())))
}

/// The hint refresh for one anchor: the source range, its replacement, and the
/// anchor text after the change.
fn hint_edit(
    source: &str,
    context: &mut Context<'_>,
    anchor: Anchor,
) -> Result<Option<(std::ops::Range<usize>, String, String)>, query::QueryErr> {
    let Some(anchor_hint) = anchor.hint else {
        return Ok(None);
    };
    if anchor.hint_source.is_none() {
        return Ok(None);
    }
    let Ok((anchor, path, _)) = context.resolve(anchor) else {
        return Ok(None);
    };
    let Some(file) = context.outline(&path)? else {
        return Ok(None);
    };
    if file.dirty {
        return Ok(None);
    }
    let Some(chain) = &anchor.symbol else {
        return Ok(None);
    };
    let hits = symbol_hits(&file.nodes, chain);
    let Some(node) = named(&hits, chain, anchor_hint) else {
        return Ok(None);
    };
    if inside_line(anchor_hint, node).is_some() {
        return Ok(None);
    }
    let (Some(source_range), Some(text_range)) = (anchor.hint_source, anchor.hint_text) else {
        return Ok(None);
    };
    let hint = &source[source_range.clone()];
    let values = if anchor_hint.form == HintForm::Position {
        [
            node.selection.start.line + 1,
            node.selection.start.character + 1,
        ]
    } else {
        node.range
    };
    let mut replacement = String::new();
    let mut tail = hint;
    let mut index = 0;
    while let Some(start) = tail.find(|ch: char| ch.is_ascii_digit()) {
        replacement.push_str(&tail[..start]);
        let end = tail[start..].bytes().take_while(u8::is_ascii_digit).count();
        replacement.push_str(&values[index].to_string());
        index += 1;
        tail = &tail[start + end..];
    }
    if let Some(rest) = tail.strip_prefix("-)") {
        replacement.push_str(&format!("-{})", values[1]));
        tail = rest;
    }
    replacement.push_str(tail);
    if replacement == hint {
        return Ok(None);
    }
    let mut after = anchor.text;
    after.replace_range(text_range, &replacement);
    Ok(Some((source_range, replacement, after)))
}
