use std::fmt;
use std::path::{Path, PathBuf};

use crate::agents::{self, Contest, RimzClaim, ToolSet};
use crate::config::McpName;
use crate::mcp::catalog::Capability;

use super::frontmatter::{self, AgentFrontmatter};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeWin {
    pub capability: Capability,
    pub message: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Origin {
    File(PathBuf),
    BuiltIn(String),
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(path) => write!(f, "{}", path.display()),
            Self::BuiltIn(kind) => write!(f, "built-in harness base {kind}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Layer {
    origin: Origin,
    base: bool,
    tools: Option<Vec<String>>,
    capabilities: bool,
    mcps: Option<Vec<String>>,
    skills: Option<Vec<String>>,
    subagents: Option<Vec<String>>,
}

impl Layer {
    fn new(fm: &AgentFrontmatter, origin: Origin) -> Self {
        Self {
            origin,
            base: false,
            tools: fm.tools.clone(),
            capabilities: fm.capabilities.is_some(),
            mcps: fm.mcps.clone(),
            skills: fm.skills.clone(),
            subagents: fm.subagents.clone(),
        }
    }

    fn list(&self, key: &str) -> Option<&[String]> {
        match key {
            "tools" => self.tools.as_deref(),
            "mcps" => self.mcps.as_deref(),
            "skills" => self.skills.as_deref(),
            _ => self.subagents.as_deref(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ListWriters(Vec<Layer>);

impl ListWriters {
    pub(super) fn own(fm: &AgentFrontmatter, path: &Path) -> Self {
        Self(vec![Layer::new(fm, Origin::File(path.to_path_buf()))])
    }

    pub(super) fn inherit(&mut self, parent: &Self) {
        self.0.extend(parent.0.iter().cloned());
    }

    pub(super) fn above_base(
        &self,
        kind: &str,
        base: &AgentFrontmatter,
        path: Option<&Path>,
    ) -> Self {
        let origin = path.map_or_else(
            || Origin::BuiltIn(kind.to_owned()),
            |path| Origin::File(path.to_path_buf()),
        );
        let mut writers = self.clone();
        let mut layer = Layer::new(base, origin);
        layer.base = true;
        layer.subagents = None;
        writers.0.push(layer);
        writers
    }

    fn holders(&self, key: &str, names: impl Fn(&str) -> bool) -> Vec<&Layer> {
        let mut holders = Vec::new();
        let mut skip_to_base = false;
        for layer in &self.0 {
            if skip_to_base && !layer.base {
                continue;
            }
            let Some(list) = layer.list(key) else {
                if key == "tools" && layer.capabilities {
                    skip_to_base = true;
                }
                continue;
            };
            if key == "subagents" {
                holders.push(layer);
                continue;
            }
            if list.iter().any(|entry| names(frontmatter::added(entry))) {
                holders.push(layer);
            }
            if !list.iter().any(|entry| frontmatter::is_plus(entry)) {
                break;
            }
        }
        holders
    }

    fn files(&self) -> String {
        let mut files: Vec<String> = Vec::new();
        for layer in &self.0 {
            let file = layer.origin.to_string();
            if !files.contains(&file) {
                files.push(file);
            }
        }
        format!("one of {}", files.join(", "))
    }
}

pub(super) struct Contested<'a> {
    pub kind: &'a str,
    pub namespace: &'a str,
    pub own: &'a Path,
    pub fm: &'a AgentFrontmatter,
    pub writers: &'a ListWriters,
}

struct LayerTexts<'a> {
    layer: &'a Layer,
    texts: Vec<String>,
}

struct Entry<'a> {
    key: &'static str,
    texts: Vec<String>,
    layers: Vec<LayerTexts<'a>>,
}

impl Contested<'_> {
    fn entry(
        &self,
        key: &'static str,
        merged: &[String],
        names: impl Fn(&str) -> bool,
    ) -> Option<Entry<'_>> {
        if !merged.iter().any(|entry| names(frontmatter::added(entry))) {
            return None;
        }
        let collect = |list: &[String]| {
            let mut texts: Vec<String> = Vec::new();
            for text in list.iter().map(|entry| frontmatter::added(entry)) {
                if names(text) && !texts.iter().any(|held| held == text) {
                    texts.push(text.to_owned());
                }
            }
            texts
        };
        let layers: Vec<LayerTexts<'_>> = self
            .writers
            .holders(key, &names)
            .into_iter()
            .filter_map(|layer| {
                let list = layer.list(key)?;
                Some(LayerTexts {
                    layer,
                    texts: collect(list),
                })
            })
            .collect();
        let texts = if layers.is_empty() {
            collect(merged)
        } else {
            let mut texts: Vec<String> = Vec::new();
            for holder in &layers {
                for text in &holder.texts {
                    if !texts.iter().any(|held| held == text) {
                        texts.push(text.clone());
                    }
                }
            }
            texts
        };
        Some(Entry { key, texts, layers })
    }

    fn file(&self, entry: &Entry<'_>) -> String {
        if entry.layers.is_empty() {
            return self.writers.files();
        }
        let mut files: Vec<String> = Vec::new();
        for holder in &entry.layers {
            let file = holder.layer.origin.to_string();
            if !files.contains(&file) {
                files.push(file);
            }
        }
        join_and(&files)
    }

    fn is_own(&self, entry: &Entry<'_>) -> bool {
        matches!(
            entry.layers.as_slice(),
            [holder] if holder.layer.origin == Origin::File(self.own.to_path_buf())
        )
    }

    fn of(&self, entry: &Entry<'_>) -> String {
        if self.is_own(entry) {
            String::new()
        } else {
            format!(" of {}", self.file(entry))
        }
    }

    fn fix(&self, entry: &Entry<'_>, literal: bool) -> String {
        let key = entry.key;
        if entry.layers.is_empty() {
            return format!(
                "remove {} from `{key}:` in {}",
                quoted(&entry.texts),
                self.file(entry),
            );
        }
        let own = Origin::File(self.own.to_path_buf());
        let edits: Vec<String> = entry
            .layers
            .iter()
            .map(|holder| {
                let file = holder.layer.origin.to_string();
                let remove = format!("remove {} from `{key}:` in {file}", quoted(&holder.texts));
                let Some(list) = holder.layer.list(key) else {
                    return remove;
                };
                let before: Vec<&str> = list.iter().map(|text| text.trim()).collect();
                let after: Vec<&str> = before
                    .iter()
                    .copied()
                    .filter(|text| {
                        !holder
                            .texts
                            .iter()
                            .any(|held| held == frontmatter::added(text))
                    })
                    .collect();
                if after.is_empty() && list.iter().any(|text| frontmatter::is_plus(text)) {
                    return format!("delete the `{key}:` line in {file}");
                }
                if !literal || holder.layer.origin != own {
                    return remove;
                }
                let render = |entries: &[&str]| format!("`{key}: [{}]`", entries.join(", "));
                format!("{remove} ({} becomes {})", render(&before), render(&after))
            })
            .collect();
        join_and(&edits)
    }

    fn native(&self, capability: Capability) -> Option<Entry<'_>> {
        if self.fm.capabilities.is_some() {
            return None;
        }
        let written = self.fm.tools.as_deref()?;
        let bases = ToolSet::parse(written).ok()?;
        let tool = agents::native_claim(self.kind, bases.bases(), capability)?;
        self.entry("tools", written, |entry| {
            frontmatter::tool_key(entry) == tool
        })
    }

    fn rimz(&self, capability: Capability) -> Option<(RimzClaim, Option<Entry<'_>>)> {
        let name = capability.name();
        let find = |key: &'static str, list: Option<&[String]>, names: &dyn Fn(&str) -> bool| {
            self.entry(key, list?, names)
        };
        let mcp = |entry: &str| entry.trim().parse::<McpName>().ok();
        let named_mcp =
            |entry: &str| mcp(entry).and_then(|entry| entry.capability()) == Some(capability);
        let named_skill = |entry: &str| entry.trim() == name;
        if let Some(entry) = find("mcps", self.fm.mcps.as_deref(), &named_mcp)
            .or_else(|| find("skills", self.fm.skills.as_deref(), &named_skill))
        {
            return Some((RimzClaim::Named, Some(entry)));
        }
        if capability == Capability::Subagents && self.fm.subagents.is_some() {
            let layers = self
                .writers
                .holders("subagents", |_| true)
                .into_iter()
                .map(|layer| LayerTexts {
                    layer,
                    texts: Vec::new(),
                })
                .collect();
            return Some((
                RimzClaim::Named,
                Some(Entry {
                    key: "subagents",
                    texts: Vec::new(),
                    layers,
                }),
            ));
        }
        let Some(written) = self.fm.mcps.as_deref() else {
            return Some((RimzClaim::Blanket, None));
        };
        let blanket = |entry: &str| mcp(entry).is_some_and(|entry| entry.serves_every_capability());
        find("mcps", Some(written), &blanket).map(|entry| (RimzClaim::Blanket, Some(entry)))
    }
}

pub(super) fn settle(contested: &Contested<'_>) -> Result<Vec<NativeWin>, String> {
    let mut wins = Vec::new();
    for capability in Capability::LISTED {
        let Some(entry) = contested.native(capability) else {
            continue;
        };
        let rimz = contested.rimz(capability);
        let native = agents::native_tool(capability);
        match agents::contest(native, rimz.as_ref().map(|(claim, _)| *claim)) {
            Some(Contest::Refused) => {
                let Some((_, Some(listed))) = &rimz else {
                    continue;
                };
                return Err(refusal(contested, &entry, listed));
            }
            Some(Contest::NativeWins) if contested.namespace != "subagents" => {
                let source = rimz.as_ref().and_then(|(_, entry)| entry.as_ref());
                wins.push(NativeWin {
                    capability,
                    message: warning(contested, capability, &entry, source),
                    path: contested.own.to_path_buf(),
                });
            }
            _ => {}
        }
    }
    Ok(wins)
}

fn warning(
    contested: &Contested<'_>,
    capability: Capability,
    native: &Entry<'_>,
    source: Option<&Entry<'_>>,
) -> String {
    let source = match source {
        None => "RimZ's default (no `mcps`)".to_owned(),
        Some(entry) => {
            let same_origin = entry
                .layers
                .iter()
                .map(|holder| &holder.layer.origin)
                .eq(native.layers.iter().map(|holder| &holder.layer.origin));
            let at = if same_origin {
                String::new()
            } else {
                format!(" of {}", contested.file(entry))
            };
            format!("{} in `{}:`{at}", quoted(&entry.texts), entry.key)
        }
    };
    let (lists, gets) = if native.layers.len() > 1 {
        ("list", "get")
    } else {
        ("lists", "gets")
    };
    format!(
        "{file} {lists} {entries} in `{key}:` and {gets} `{name}` from {source}; using \
         native delegation. To delegate through RimZ instead, {fix}",
        file = contested.file(native),
        entries = quoted(&native.texts),
        key = native.key,
        name = capability.name(),
        fix = contested.fix(native, true),
    )
}

fn refusal(contested: &Contested<'_>, native: &Entry<'_>, listed: &Entry<'_>) -> String {
    let (claim, fix) = if listed.key == "subagents" {
        (
            format!("sets `subagents:`{}", contested.of(listed)),
            format!("drop `subagents:` from {}", contested.file(listed)),
        )
    } else {
        (
            format!(
                "names {} in `{}:`{}",
                quoted(&listed.texts),
                listed.key,
                contested.of(listed)
            ),
            contested.fix(listed, false),
        )
    };
    format!(
        "lists {entries} in `{key}:`{at} and {claim}; each says how this seat delegates, so keep \
         the one it uses: {native_fix}, or {fix}",
        entries = quoted(&native.texts),
        key = native.key,
        at = contested.of(native),
        native_fix = contested.fix(native, false),
    )
}

fn join_and(items: &[String]) -> String {
    match items.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => items.concat(),
    }
}

fn quoted(texts: &[String]) -> String {
    let quoted: Vec<String> = texts.iter().map(|text| format!("`{text}`")).collect();
    join_and(&quoted)
}

pub(crate) fn launch_warning(
    kind: &str,
    capability: Capability,
    source: &str,
    profile: Option<(&Path, &[String])>,
    base: Option<&Path>,
) -> String {
    let entry = agents::native_tool(capability).unwrap_or_default();
    let base = base.map_or_else(
        || format!("the {kind} harness base"),
        |path| path.display().to_string(),
    );
    let place = match profile {
        Some((path, chain)) => format!(
            "{} or the file of its chain ({}, then {base}) that lists it",
            path.display(),
            chain.join(" → ")
        ),
        None => format!("the launch's profile or {base}"),
    };
    format!(
        "this launch lists `{entry}` in `tools:` and gets `{name}` from {source}; using \
         native delegation. To delegate through RimZ instead, remove `{entry}` from `tools:` in \
         {place}",
        name = capability.name(),
    )
}
