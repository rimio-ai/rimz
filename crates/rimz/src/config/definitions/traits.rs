use std::collections::BTreeMap;
use std::path::Path;

use crate::config::PromptSource;
use crate::harness::team_prompt::{SHIPPED_REFLECT, reflect_copy_path};
use crate::packs::ClaimResolution;

use super::{DefinitionCause, DefinitionErr, TextRead};

pub(super) struct Pieces {
    pub sources: Vec<PromptSource>,
    pub shipped_reflect: bool,
}

pub(super) struct ConsensusInput<'a> {
    pub home: &'a Path,
    pub claims: &'a BTreeMap<String, ClaimResolution>,
    pub held_repo: &'a BTreeMap<String, crate::trust::HeldItemRefusal>,
    pub source: &'a Path,
    pub name: &'a str,
    pub names: &'a [String],
    pub stages: &'a [String],
}

pub(super) fn consensus(
    input: &ConsensusInput<'_>,
    read: impl Fn(&Path) -> TextRead,
) -> Result<Pieces, DefinitionErr> {
    let ConsensusInput {
        home,
        claims,
        held_repo,
        source,
        name,
        names,
        stages,
    } = *input;
    let fail =
        |message: String| DefinitionErr::new(source, format!("team '{name}' consensus: {message}"));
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
        if let Some(refusal) = held_repo.get(piece) {
            return Err(DefinitionErr::new(source, refusal.to_string())
                .with_cause(DefinitionCause::HeldItem(refusal.clone())));
        }
        if piece == "reflect" && !claims.contains_key(piece) {
            pieces.shipped_reflect = true;
            pieces.sources.push(PromptSource::Text {
                origin: reflect_copy_path(home),
                text: SHIPPED_REFLECT.trim().to_owned(),
            });
            continue;
        }
        let path = claimed(home, claims, piece).map_err(&fail)?;
        let text = read(path)
            .map_err(|error| fail(format!("cannot read trait '{}': {error}", path.display())))?;
        pieces.sources.push(PromptSource::Text {
            origin: path.to_owned(),
            text: text.trim().to_owned(),
        });
    }
    if pieces.shipped_reflect && !stages.iter().any(|stage| stage == "Reflect") {
        return Err(DefinitionErr::new(
            source,
            format!(
                "team '{name}' lists the shipped `reflect` consensus piece but declares no `Reflect` \
                 stage; add a `Reflect` stage, or drop `reflect` from `consensus`"
            ),
        ));
    }
    Ok(pieces)
}

fn claimed<'a>(
    home: &Path,
    paths: &'a BTreeMap<String, ClaimResolution>,
    name: &str,
) -> Result<&'a Path, String> {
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

#[expect(
    clippy::too_many_arguments,
    reason = "renders craft traits against machine, repo, and held repo trait tables"
)]
pub(super) fn render(
    home: &Path,
    machine: &BTreeMap<String, ClaimResolution>,
    repo: &BTreeMap<String, ClaimResolution>,
    held_repo: &BTreeMap<String, crate::trust::HeldItemRefusal>,
    source: &Path,
    body: &str,
    entries: &[ScopedTrait],
    read: impl Fn(TraitScope, &Path) -> TextRead,
) -> Result<String, DefinitionErr> {
    for entry in entries {
        if entry.scope == TraitScope::Repo
            && let Some(refusal) = held_repo.get(&entry.name)
        {
            return Err(DefinitionErr::new(source, refusal.to_string())
                .with_cause(DefinitionCause::HeldItem(refusal.clone())));
        }
    }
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
