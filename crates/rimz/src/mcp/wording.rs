use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::catalog::{Capability, Purpose, TOOLS, Tool};

macro_rules! built_in {
    ($($path:literal),* $(,)?) => {
        [$(($path, include_str!(concat!("tools/", $path))),)*]
    };
}

const BUILT_IN: [(&str, &str); 41] = built_in![
    "instructions.md",
    "guide.md",
    "tasks.md",
    "join.md",
    "stop.md",
    "rimz-lsp/instructions.md",
    "rimz-lsp/lsp.md",
    "rimz-shell/instructions.md",
    "rimz-shell/shell.md",
    "rimz-watch/instructions.md",
    "rimz-watch/watch.md",
    "guides/conditions.md",
    "rimz-subagents/instructions.md",
    "rimz-subagents/subagent.md",
    "rimz-agents/instructions.md",
    "rimz-agents/agent.md",
    "rimz-teams/instructions.md",
    "rimz-teams/team.md",
    "rimz-workflow/instructions.md",
    "rimz-workflow/workflow.md",
    "rimz-workflow/guides/steering.md",
    "rimz-workflow/guides/debugging.md",
    "rimz-loop/instructions.md",
    "rimz-loop/schedule.md",
    "rimz-loop/guides/managing.md",
    "rimz-message/instructions.md",
    "rimz-message/message.md",
    "rimz-ask/instructions.md",
    "rimz-ask/ask.md",
    "rimz-control/instructions.md",
    "rimz-control/self_stop.md",
    "rimz-control/self_compact.md",
    "rimz-control/self_molt.md",
    "rimz-control/guides/fresh-eyes.md",
    "rimz-notes/instructions.md",
    "rimz-notes/notes.md",
    "rimz-blackboard/instructions.md",
    "rimz-blackboard/blackboard_flip.md",
    "rimz-blackboard/blackboard_record.md",
    "rimz-submit/instructions.md",
    "rimz-submit/submit.md",
];

const CONDITIONS_GUIDE: &str = "guides/conditions.md";

const SHARED: &str = "instructions.md";

#[cfg(test)]
const FIRST_LINE_LIMIT: usize = 250;

const TEXT_LIMIT: usize = 4096;

pub struct Text {
    text: Cow<'static, str>,
    path: Option<PathBuf>,
}

impl Text {
    fn built_in(text: &'static str) -> Self {
        Self {
            text: Cow::Borrowed(text.trim()),
            path: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordingWarning {
    group: Option<Capability>,
    file: Option<&'static str>,
    message: String,
}

impl std::fmt::Display for WordingWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub struct Wording {
    files: BTreeMap<&'static str, Text>,
    warnings: Vec<WordingWarning>,
}

impl Wording {
    pub fn built_in() -> Self {
        let files = BUILT_IN
            .iter()
            .map(|(path, text)| (*path, Text::built_in(text)))
            .collect();
        Self {
            files,
            warnings: Vec::new(),
        }
    }

    fn read(dir: &Path) -> Self {
        let mut wording = Self::built_in();
        let mut found = Vec::new();
        let depth = BUILT_IN
            .iter()
            .map(|(path, _)| path.matches('/').count())
            .max()
            .unwrap_or_default();
        if let Err(err) = markdown_files(dir, dir, depth, &mut found, &mut wording.warnings)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            wording.warnings.push(WordingWarning {
                group: None,
                file: None,
                message: format!(
                    "{} cannot be read, so the built-in text is served: {err}",
                    dir.display()
                ),
            });
        }
        found.sort();
        for (relative, path) in found {
            let Some(&(known, _)) = BUILT_IN.iter().find(|(known, _)| *known == relative) else {
                wording.warnings.push(misplaced(dir, &relative, &path));
                continue;
            };
            let text = match std::fs::read(&path) {
                Ok(bytes) => String::from_utf8(bytes)
                    .map(|text| text.trim().to_owned())
                    .map_err(|_| "it is not UTF-8".to_owned()),
                Err(err) => Err(format!("it cannot be read: {err}")),
            };
            match text.and_then(|text| match breach(known, &text) {
                Some(reason) => Err(reason),
                None => Ok(text),
            }) {
                Ok(text) => {
                    let text = Text {
                        text: Cow::Owned(text),
                        path: Some(path),
                    };
                    wording.files.insert(known, text);
                }
                Err(reason) => wording.reject(known, path, &reason),
            }
        }
        if let Some(reason) = wording.instructions_breach() {
            for group in Capability::ALL {
                wording.revert(&group_sentence(group), &reason);
            }
            wording.revert(SHARED, &reason);
        }
        wording
    }

    pub fn read_home() -> Self {
        Self::read(&crate::disk::paths::mcps_dir_under(
            &crate::disk::paths::rimz_home(),
        ))
    }

    pub fn warnings(&self) -> &[WordingWarning] {
        &self.warnings
    }

    pub fn warnings_for<'a>(
        &'a self,
        groups: &'a [Capability],
    ) -> impl Iterator<Item = &'a WordingWarning> {
        self.warnings.iter().filter(|warning| match warning.file {
            Some(CONDITIONS_GUIDE) => serves_conditions(groups),
            _ => warning.group.is_none_or(|group| groups.contains(&group)),
        })
    }

    pub fn description(&self, tool: &Tool) -> &Text {
        self.file(&tool.wording_path())
    }

    pub fn instructions(&self, groups: &[Capability]) -> String {
        let first = first_line(groups);
        let mut lines: Vec<&str> = Vec::with_capacity(groups.len() + 4);
        lines.push(&first);
        lines.extend(
            Capability::ALL
                .into_iter()
                .filter(|group| groups.contains(group))
                .map(|group| self.file(&group_sentence(group)).text()),
        );
        if groups.iter().any(|group| group.starts_things()) {
            lines.push(STARTED_SENTENCE);
        }
        if groups.iter().any(|group| has_guides(*group)) {
            lines.push(GUIDE_SENTENCE);
        }
        lines.push(self.file(SHARED).text());
        lines.join("\n")
    }

    pub(super) fn instruction_paths<'a>(
        &'a self,
        groups: &'a [Capability],
    ) -> impl Iterator<Item = &'a Path> {
        Capability::ALL
            .into_iter()
            .filter(|group| groups.contains(group))
            .map(group_sentence)
            .chain([SHARED.to_owned()])
            .filter_map(|path| self.file(&path).path())
    }

    pub fn guide(&self, groups: &[Capability], name: &str) -> Result<&str, Vec<String>> {
        let served = guide_names(groups);
        if !served.iter().any(|known| known == name) {
            return Err(served);
        }
        let path = match name.split_once('/') {
            Some((group, guide)) => format!("{group}/guides/{guide}.md"),
            None => format!("guides/{name}.md"),
        };
        Ok(self.file(&path).text())
    }

    #[cfg(test)]
    pub(crate) fn breaches(&self) -> Vec<String> {
        let mut breaches: Vec<String> = self
            .files
            .iter()
            .filter_map(|(path, text)| Some(format!("{path}: {}", breach(path, text.text())?)))
            .collect();
        if let Some(reason) = self.first_line_breach() {
            breaches.push(format!("the group instructions: {reason}"));
        }
        if let Some(reason) = self.instructions_breach() {
            breaches.push(format!("{SHARED}: {reason}"));
        }
        breaches
    }

    #[cfg(test)]
    fn first_line_breach(&self) -> Option<String> {
        let instructions = self.instructions(&Capability::ALL);
        let length = instructions
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .count();
        (length > FIRST_LINE_LIMIT).then(|| {
            format!(
                "the instructions' first line, with every group served, would hold {length} \
                 characters, over the {FIRST_LINE_LIMIT} Codex shows"
            )
        })
    }

    fn instructions_breach(&self) -> Option<String> {
        let length = self.instructions(&Capability::ALL).chars().count();
        (length > TEXT_LIMIT).then(|| {
            format!(
                "the instructions with every group would hold {length} characters, over the \
                 {TEXT_LIMIT} Claude keeps"
            )
        })
    }

    fn revert(&mut self, path: &str, reason: &str) {
        let Some(&(known, raw)) = BUILT_IN.iter().find(|(known, _)| *known == path) else {
            return;
        };
        let Some(user) = self
            .files
            .insert(known, Text::built_in(raw))
            .and_then(|user| user.path)
        else {
            return;
        };
        self.reject(known, user, reason);
    }

    fn reject(&mut self, known: &'static str, path: PathBuf, reason: &str) {
        let group = known
            .split_once('/')
            .and_then(|(group, _)| Capability::from_name(group));
        self.warnings.push(WordingWarning {
            group,
            file: Some(known),
            message: format!(
                "{} is not used, so the built-in text is served: {reason}",
                path.display()
            ),
        });
    }

    fn file(&self, path: &str) -> &Text {
        // built_in fills every BUILT_IN path and replacements only overwrite.
        self.files
            .get(path)
            .expect("every wording path is built in")
    }
}

fn breach(path: &str, text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return Some("it is empty".to_owned());
    }
    if let Some(tool) = TOOLS.iter().find(|tool| tool.wording_path() == path) {
        let length = text.chars().count() + tool.argument_text_len();
        return (length > TEXT_LIMIT).then(|| {
            format!(
                "`{}`'s description and its arguments' descriptions would hold {length} \
                 characters, over the {TEXT_LIMIT} Claude keeps",
                tool.name
            )
        });
    }
    let sentence = Capability::ALL
        .into_iter()
        .any(|group| group_sentence(group) == path);
    (sentence && text.contains('\n')).then(|| "a group's instructions are one line".to_owned())
}

fn markdown_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    found: &mut Vec<(String, PathBuf)>,
    warnings: &mut Vec<WordingWarning>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(err) => {
                warnings.push(unreadable_folder(root, dir, &err));
                continue;
            }
        };
        if path.is_dir() {
            if depth == 0 {
                continue;
            }
            if let Err(err) = markdown_files(root, &path, depth - 1, found, warnings) {
                warnings.push(unreadable_folder(root, &path, &err));
            }
            continue;
        }
        if path.extension().is_none_or(|extension| extension != "md") {
            continue;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        let relative: Vec<_> = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect();
        found.push((relative.join("/"), path));
    }
    Ok(())
}

fn unreadable_folder(root: &Path, dir: &Path, err: &std::io::Error) -> WordingWarning {
    let group = dir
        .strip_prefix(root)
        .ok()
        .and_then(|relative| relative.components().next())
        .and_then(|first| Capability::from_name(&first.as_os_str().to_string_lossy()));
    WordingWarning {
        group,
        file: None,
        message: format!(
            "{} cannot be read, so no file in it is used: {err}",
            dir.display()
        ),
    }
}

fn misplaced(dir: &Path, relative: &str, path: &Path) -> WordingWarning {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    let mut same_name = BUILT_IN
        .iter()
        .map(|(known, _)| *known)
        .filter(|known| known.rsplit('/').next() == Some(name));
    let belongs = match (same_name.next(), same_name.next()) {
        (Some(known), None) => format!("; it belongs at {}", dir.join(known).display()),
        _ => String::new(),
    };
    WordingWarning {
        group: None,
        file: None,
        message: format!(
            "{} is ignored: RimZ has no wording file {relative}{belongs}",
            path.display()
        ),
    }
}

pub(super) fn has_guides(group: Capability) -> bool {
    !guide_names(&[group]).is_empty()
}

fn serves_conditions(groups: &[Capability]) -> bool {
    groups.contains(&Capability::Watch) || groups.contains(&Capability::Loop)
}

fn guide_names(groups: &[Capability]) -> Vec<String> {
    BUILT_IN
        .iter()
        .filter_map(|(path, _)| {
            if *path == CONDITIONS_GUIDE {
                return serves_conditions(groups).then(|| "conditions".to_owned());
            }
            let (group, file) = path.split_once("/guides/")?;
            let group = Capability::from_name(group).filter(|group| groups.contains(group))?;
            Some(format!("{}/{}", group.name(), file.strip_suffix(".md")?))
        })
        .collect()
}

fn first_line(groups: &[Capability]) -> String {
    let starting = groups.iter().any(|group| group.starts_things());
    let mut purposes: Vec<Purpose> = if groups.is_empty() {
        Vec::new()
    } else {
        super::catalog::tools_for(groups)
            .map(|tool| tool.purpose)
            .filter(|purpose| starting || *purpose != Purpose::Started)
            .collect()
    };
    purposes.sort();
    purposes.dedup();
    let phrases: Vec<&str> = purposes.into_iter().map(Purpose::phrase).collect();
    let phrases = match phrases.as_slice() {
        [] => return "RimZ tools.".to_owned(),
        [one] => (*one).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    };
    format!("RimZ tools to {phrases}.")
}

fn group_sentence(group: Capability) -> String {
    format!("{}/instructions.md", group.name())
}

const STARTED_SENTENCE: &str = "Each start returns an `id` (`<kind>:<name>`), how its result \
                                arrives in `report`, and any `warnings`; use `tasks`, `join`, and \
                                `stop` to list, block on, or end what you started.";
const GUIDE_SENTENCE: &str = "Use `guide` to load a usage guide a tool description names.";

#[cfg(test)]
#[path = "wording_tests.rs"]
mod tests;
