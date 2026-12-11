//! Trait fragments substituted into definition crafts, and the consensus
//! pieces a team composes after its consensus.

use std::collections::BTreeMap;
use std::path::Path;

use crate::config::PromptSource;
use crate::harness::team_prompt::{SHIPPED_REFLECT, reflect_copy_path};
use crate::packs::ClaimResolution;

use super::{DefinitionErr, TextRead};

pub(super) struct Pieces {
    pub sources: Vec<PromptSource>,
    /// Whether `reflect` resolved to [`SHIPPED_REFLECT`], whose wording names a
    /// `Reflect` stage and the `rimz-reflect` skill.
    pub shipped_reflect: bool,
}

/// Resolve the trait names a team lists in `consensus`, in order and each once.
/// `reflect` with no home or pack claim is the piece RimZ ships. Errors are the
/// whole refusal, naming team `name`.
pub(super) fn consensus(
    home: &Path,
    claims: &BTreeMap<String, ClaimResolution>,
    name: &str,
    names: &[String],
    stages: &[String],
    read: impl Fn(&Path) -> Result<String, String>,
) -> Result<Pieces, String> {
    let fail = |message: String| format!("team '{name}' consensus: {message}");
    let mut seen = Vec::new();
    let mut pieces = Pieces {
        sources: Vec::new(),
        shipped_reflect: false,
    };
    for piece in names {
        if seen.contains(piece) {
            continue;
        }
        seen.push(piece.clone());
        if piece == "reflect" && !claims.contains_key(piece) {
            pieces.shipped_reflect = true;
            pieces.sources.push(PromptSource::Text {
                origin: reflect_copy_path(home),
                text: SHIPPED_REFLECT.trim().to_owned(),
            });
            continue;
        }
        let path = claimed(home, claims, piece).map_err(fail)?;
        let text = read(path)
            .map_err(|error| fail(format!("cannot read trait '{}': {error}", path.display())))?;
        pieces.sources.push(PromptSource::Text {
            origin: path.to_owned(),
            text: text.trim().to_owned(),
        });
    }
    if pieces.shipped_reflect && !stages.iter().any(|stage| stage == "Reflect") {
        return Err(format!(
            "team '{name}' lists the shipped `reflect` consensus piece but declares no `Reflect` \
             stage; add a `Reflect` stage, or drop `reflect` from `consensus`"
        ));
    }
    Ok(pieces)
}

/// The file a trait name resolves to, or the refusal in the trait wording.
fn claimed<'a>(
    home: &Path,
    paths: &'a BTreeMap<String, ClaimResolution>,
    name: &str,
) -> Result<&'a Path, String> {
    // Trait names address one file in the trait tree, never an arbitrary path.
    if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\']) {
        return Err(format!("invalid trait name '{name}'"));
    }
    match paths.get(name) {
        None => Err(format!(
            "cannot read trait '{}': no such trait",
            home.join("traits").join(format!("{name}.md")).display()
        )),
        Some(ClaimResolution::Home(path)) => Ok(path),
        Some(ClaimResolution::Pack(claim)) => Ok(&claim.path),
        Some(ClaimResolution::Conflict { message, .. }) => Err(message.clone()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TraitScope {
    Machine,
    Repo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ScopedTrait {
    pub name: String,
    pub scope: TraitScope,
}

pub(super) fn scoped(names: Option<&[String]>, scope: TraitScope) -> Vec<ScopedTrait> {
    names
        .unwrap_or_default()
        .iter()
        .map(|name| ScopedTrait {
            name: name.clone(),
            scope,
        })
        .collect()
}

pub(super) fn render(
    home: &Path,
    machine: &BTreeMap<String, ClaimResolution>,
    repo: &BTreeMap<String, ClaimResolution>,
    source: &Path,
    body: &str,
    entries: &[ScopedTrait],
    read: impl Fn(TraitScope, &Path) -> TextRead,
) -> Result<String, DefinitionErr> {
    if !entries.is_empty() && !body.contains("${traits}") {
        let mut names: Vec<&str> = Vec::new();
        for entry in entries {
            if !names.contains(&entry.name.as_str()) {
                names.push(&entry.name);
            }
        }
        return Err(DefinitionErr::new(
            source,
            format!("names traits {names:?} but its body has no `${{traits}}` token"),
        ));
    }
    let mut seen: Vec<&Path> = Vec::new();
    let mut fragments = Vec::new();
    for entry in entries {
        let paths = match entry.scope {
            TraitScope::Machine => machine,
            TraitScope::Repo => repo,
        };
        let path =
            claimed(home, paths, &entry.name).map_err(|error| DefinitionErr::new(source, error))?;
        if seen.contains(&path) {
            continue;
        }
        let text = read(entry.scope, path).map_err(|error| {
            DefinitionErr::new(
                source,
                format!("cannot read trait '{}': {error}", path.display()),
            )
        })?;
        seen.push(path);
        fragments.push(text.trim().to_owned());
    }
    let traits = fragments.join("\n\n");
    let Some((head, tail)) = body.split_once("${traits}") else {
        return Ok(body.trim().to_owned());
    };
    let mut rendered = format!("{head}{traits}");
    let mut rest = tail;
    while let Some((before, after)) = rest.split_once("${traits}") {
        rendered.push_str(before.trim_end_matches('\n'));
        rendered.push_str("\n\n");
        rest = after.trim_start_matches('\n');
    }
    rendered.push_str(rest);
    Ok(rendered.trim().to_owned())
}
