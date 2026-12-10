//! Immutable, content-addressed copies for skill policy and system SSH configuration.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::ops::Range;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::agents::ManualSkill;

use super::{SandboxErr, SkipReason};

#[derive(Debug)]
pub(super) enum MaterializeErr {
    Unusable { path: PathBuf, reason: SkipReason },
    Sandbox(SandboxErr),
}

impl From<SandboxErr> for MaterializeErr {
    fn from(error: SandboxErr) -> Self {
        Self::Sandbox(error)
    }
}

struct Entry {
    path: PathBuf,
    permissions: fs::Permissions,
    bytes: Option<Vec<u8>>,
}

pub struct PlannedCopy {
    pub source: PathBuf,
    pub target: PathBuf,
    entries: Vec<Entry>,
    parent_dir: PathBuf,
}

pub(super) fn plan(
    skills_dir: &Path,
    source: &Path,
    kind: ManualSkill,
    confined: bool,
) -> Result<PlannedCopy, MaterializeErr> {
    super::validate_path(skills_dir)?;
    let mut entries = Vec::new();
    // A `confined` copy keeps only what lies inside the skill directory, so a link a project
    // skill carries out of it copies nothing from outside.
    let root = confined
        .then(|| source.canonicalize())
        .transpose()
        .map_err(|error| unreadable(source, error))?;
    collect(
        source,
        Path::new(""),
        root.as_deref(),
        &mut Vec::new(),
        &mut entries,
    )?;
    plan_entries(skills_dir, source, kind, entries)
}

fn plan_entries(
    skills_dir: &Path,
    source: &Path,
    kind: ManualSkill,
    mut entries: Vec<Entry>,
) -> Result<PlannedCopy, MaterializeErr> {
    let target = skills_dir.join(digest(&entries, kind));
    rewrite(&mut entries, source, kind)?;
    Ok(PlannedCopy {
        source: source.to_path_buf(),
        target,
        entries,
        parent_dir: skills_dir.to_path_buf(),
    })
}

pub(super) fn plan_ssh_config(
    parent_dir: &Path,
    source: &Path,
) -> Option<(PlannedCopy, PathBuf, PathBuf)> {
    let canonical = source.canonicalize().ok()?;
    let base = crate::utils::env::absolute_path(source.parent()?).ok()?;
    let mut pending = vec![canonical.clone()];
    let mut visited = BTreeSet::new();
    let mut files = BTreeMap::new();
    while let Some(path) = pending.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let includes = ssh_includes(&bytes, &base);
        pending.extend(
            includes
                .iter()
                .flat_map(|include| &include.paths)
                .filter_map(|(_, canonical)| canonical.clone()),
        );
        files.insert(path, (metadata.permissions(), bytes, includes));
    }
    // Only the root's includes reach other files, so fewer than two means no readable
    // root or nothing it includes to mirror.
    if files.len() < 2 {
        return None;
    }
    let names: BTreeMap<_, _> = files
        .keys()
        .map(|path| {
            (
                path.clone(),
                PathBuf::from(hex::encode(Sha256::digest(
                    path.as_os_str().as_encoded_bytes(),
                ))),
            )
        })
        .collect();
    let capture = |target: &Path| {
        files
            .iter()
            .map(|(path, (permissions, bytes, includes))| Entry {
                path: names[path].clone(),
                permissions: fs::Permissions::from_mode(permissions.mode() & !0o022),
                bytes: Some(rewrite_ssh_config(bytes, includes, &names, target)),
            })
            .collect::<Vec<_>>()
    };
    // A NUL cannot occur in a host path, so kept host paths cannot alias the placeholder.
    let target = parent_dir.join(tagged_digest(
        &capture(Path::new("/\0ssh-config")),
        b"ssh-config-v1",
    ));
    let copy = PlannedCopy {
        source: source.to_path_buf(),
        entries: capture(&target),
        target,
        parent_dir: parent_dir.to_path_buf(),
    };
    Some((copy, names[&canonical].clone(), canonical))
}

struct SshInclude {
    line: Range<usize>,
    paths: Vec<(PathBuf, Option<PathBuf>)>,
}

fn ssh_includes(bytes: &[u8], base: &Path) -> Vec<SshInclude> {
    const MATCH_OPTIONS: glob::MatchOptions = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: true,
    };
    let mut includes = Vec::new();
    let mut offset = 0;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let range = offset..offset + line.len();
        offset = range.end;
        let text = String::from_utf8_lossy(line);
        let Some((keyword, arguments)) = text
            .trim_ascii()
            .split_once(|ch: char| ch.is_ascii_whitespace() || ch == '=')
        else {
            continue;
        };
        if !keyword.eq_ignore_ascii_case("include") {
            continue;
        }
        let Some(arguments) = shlex::split(
            arguments.trim_start_matches(|ch: char| ch.is_ascii_whitespace() || ch == '='),
        ) else {
            continue;
        };
        let mut paths = Vec::new();
        for argument in arguments {
            if argument.starts_with('~') {
                paths.push((PathBuf::from(argument), None));
                continue;
            }
            let pattern = if Path::new(&argument).is_absolute() {
                argument
            } else {
                format!(
                    "{}/{}",
                    glob::Pattern::escape(&base.to_string_lossy()),
                    argument
                )
            };
            if let Ok(matches) = glob::glob_with(&pattern, MATCH_OPTIONS) {
                paths.extend(matches.filter_map(Result::ok).map(|path| {
                    let canonical = path.canonicalize().ok();
                    (path, canonical)
                }));
            }
        }
        includes.push(SshInclude { line: range, paths });
    }
    includes
}

fn rewrite_ssh_config(
    bytes: &[u8],
    includes: &[SshInclude],
    names: &BTreeMap<PathBuf, PathBuf>,
    target: &Path,
) -> Vec<u8> {
    let mut rewritten = Vec::new();
    let mut offset = 0;
    for include in includes {
        rewritten.extend_from_slice(&bytes[offset..include.line.start]);
        let line = &bytes[include.line.clone()];
        if include.paths.is_empty() {
            rewritten.extend_from_slice(b"# ");
            rewritten.extend_from_slice(line);
        } else {
            rewritten.extend_from_slice(b"Include");
            for (path, canonical) in &include.paths {
                let copy = canonical
                    .as_ref()
                    .and_then(|path| names.get(path))
                    .map(|name| target.join(name));
                let path = copy.as_deref().unwrap_or(path);
                let quoted = glob::Pattern::escape(&path.to_string_lossy())
                    .replace('\\', r"\\\\")
                    .replace('"', r#"\""#);
                rewritten.extend_from_slice(format!(" \"{quoted}\"").as_bytes());
            }
            if line.ends_with(b"\n") {
                rewritten.push(b'\n');
            }
        }
        offset = include.line.end;
    }
    rewritten.extend_from_slice(&bytes[offset..]);
    rewritten
}

pub(super) fn apply(copy: &PlannedCopy) -> Result<(), SandboxErr> {
    let PlannedCopy {
        target,
        entries,
        parent_dir,
        ..
    } = copy;
    crate::disk::paths::ensure_private_runtime_dir(parent_dir)?;
    if target.is_dir() {
        return Ok(());
    }
    let temp = parent_dir.join(format!(".{}", uuid::Uuid::now_v7()));
    crate::disk::paths::ensure_private_runtime_dir(&temp)?;
    let result = (|| {
        for entry in entries {
            let path = temp.join(&entry.path);
            match &entry.bytes {
                Some(bytes) => fs::write(&path, bytes),
                None => fs::create_dir(&path),
            }
            .map_err(|error| io_error(&path, error))?;
        }
        for entry in entries.iter().rev() {
            let path = temp.join(&entry.path);
            let mut permissions = entry.permissions.clone();
            if entry.bytes.is_none() {
                permissions.set_mode(permissions.mode() | 0o700);
            }
            fs::set_permissions(&path, permissions).map_err(|error| io_error(&path, error))?;
        }
        match fs::rename(&temp, target) {
            Ok(()) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty
                ) && target.is_dir() =>
            {
                Ok(())
            }
            Err(error) => Err(io_error(target, error)),
        }
    })();
    if temp.exists() {
        fs::remove_dir_all(&temp).map_err(|error| io_error(&temp, error))?;
    }
    result
}

fn io_error(path: &Path, source: io::Error) -> SandboxErr {
    SandboxErr::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn unreadable(path: &Path, error: io::Error) -> MaterializeErr {
    MaterializeErr::Unusable {
        path: path.to_path_buf(),
        reason: SkipReason::Unreadable(error),
    }
}

fn collect(
    source: &Path,
    relative: &Path,
    root: Option<&Path>,
    ancestors: &mut Vec<PathBuf>,
    entries: &mut Vec<Entry>,
) -> Result<(), MaterializeErr> {
    let canonical = source
        .canonicalize()
        .map_err(|error| unreadable(source, error))?;
    if ancestors.contains(&canonical) {
        return Err(unreadable(
            source,
            io::Error::new(
                io::ErrorKind::InvalidData,
                "skill contains a directory symlink cycle",
            ),
        ));
    }
    ancestors.push(canonical);
    let mut children = fs::read_dir(source)
        .and_then(|children| children.collect::<Result<Vec<_>, _>>())
        .map_err(|error| unreadable(source, error))?;
    children.sort_by_key(fs::DirEntry::file_name);
    for child in children {
        let path = child.path();
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                tracing::debug!(path = %path.display(), "skipping broken skill symlink");
                continue;
            }
            Err(error) => return Err(unreadable(&path, error)),
        };
        if let Some(root) = root
            && child.file_type().is_ok_and(|kind| kind.is_symlink())
            && !path
                .canonicalize()
                .is_ok_and(|target| target.starts_with(root))
        {
            tracing::debug!(path = %path.display(), "leaving a link out of its skill out of the copy");
            continue;
        }
        let relative = relative.join(child.file_name());
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(unreadable(
                &path,
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "skill contains a non-file entry",
                ),
            ));
        }
        entries.push(Entry {
            path: relative.clone(),
            permissions: metadata.permissions(),
            bytes: if metadata.is_file() {
                Some(fs::read(&path).map_err(|error| unreadable(&path, error))?)
            } else {
                None
            },
        });
        if metadata.is_dir() {
            collect(&path, &relative, root, ancestors, entries)?;
        }
    }
    ancestors.pop();
    Ok(())
}

fn digest(entries: &[Entry], kind: ManualSkill) -> String {
    let domain = match kind {
        ManualSkill::Unsupported => b"unsupported-v1".as_slice(),
        ManualSkill::Frontmatter => b"frontmatter-v2".as_slice(),
        ManualSkill::OpenAiPolicy => b"openai-policy-v2".as_slice(),
    };
    tagged_digest(entries, domain)
}

fn tagged_digest(entries: &[Entry], domain: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(domain);
    for entry in entries {
        let path = entry.path.as_os_str().as_encoded_bytes();
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path);
        hash.update(entry.permissions.mode().to_le_bytes());
        hash.update([u8::from(entry.bytes.is_some())]);
        if let Some(bytes) = &entry.bytes {
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
    }
    hex::encode(hash.finalize())
}

fn rewrite(
    entries: &mut Vec<Entry>,
    source: &Path,
    kind: ManualSkill,
) -> Result<(), MaterializeErr> {
    let metadata = match kind {
        ManualSkill::Frontmatter => "SKILL.md",
        ManualSkill::OpenAiPolicy => "agents/openai.yaml",
        ManualSkill::Unsupported => return Ok(()),
    };
    let index = entries
        .iter()
        .position(|entry| entry.path == Path::new(metadata));
    let text = index
        .map(|index| {
            let bytes = entries[index].bytes.as_deref().ok_or_else(|| {
                unreadable(
                    &source.join(metadata),
                    io::Error::from(io::ErrorKind::IsADirectory),
                )
            })?;
            std::str::from_utf8(bytes).map_err(|error| {
                unreadable(
                    &source.join(metadata),
                    io::Error::new(io::ErrorKind::InvalidData, error),
                )
            })
        })
        .transpose()?;
    let edited = match kind {
        ManualSkill::Frontmatter => {
            let Some(text) = text else {
                return Ok(());
            };
            frontmatter_user_only(text)
        }
        ManualSkill::OpenAiPolicy => openai_policy_user_only(text),
        ManualSkill::Unsupported => return Ok(()),
    }
    .map_err(|reason| MaterializeErr::Unusable {
        path: source.join(metadata),
        reason: SkipReason::Metadata(reason),
    })?;
    if let Some(index) = index {
        entries[index].bytes = Some(edited.into_bytes());
        return Ok(());
    }
    if let Some(agents) = entries
        .iter()
        .find(|entry| entry.path == Path::new("agents"))
    {
        if agents.bytes.is_some() {
            return Err(unreadable(
                &source.join("agents"),
                io::Error::from(io::ErrorKind::NotADirectory),
            ));
        }
    } else {
        entries.push(Entry {
            path: PathBuf::from("agents"),
            permissions: fs::Permissions::from_mode(0o755),
            bytes: None,
        });
    }
    entries.push(Entry {
        path: PathBuf::from(metadata),
        permissions: fs::Permissions::from_mode(0o644),
        bytes: Some(edited.into_bytes()),
    });
    Ok(())
}

fn mapping_key(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_matches([' ', '\t', '\r', '\n']);
    let (key, value) = if line.starts_with(['\'', '"']) {
        let end = quoted_end(line)?;
        let key = &line[1..end - 1];
        let value = line[end..]
            .trim_start_matches([' ', '\t'])
            .strip_prefix(':')?;
        (key, value)
    } else {
        let (key, value) = line.split_once(':')?;
        (key.trim_matches([' ', '\t']), value)
    };
    if key.contains('\\') || (!value.is_empty() && !value.starts_with([' ', '\t', '\r', '\n'])) {
        return None;
    }
    Some((key, value.trim_matches([' ', '\t', '\r', '\n'])))
}

fn quoted_end(text: &str) -> Option<usize> {
    let quote = text.as_bytes()[0];
    let mut bytes = text.bytes().enumerate().skip(1).peekable();
    while let Some((index, byte)) = bytes.next() {
        if quote == b'"' && byte == b'\\' {
            bytes.next();
            continue;
        }
        if byte != quote {
            continue;
        }
        if quote == b'\'' && bytes.peek().is_some_and(|(_, next)| *next == quote) {
            bytes.next();
            continue;
        }
        return Some(index + 1);
    }
    None
}

fn flow_closes_on_line(node: &str) -> bool {
    let bytes = node.as_bytes();
    let mut brackets = Vec::new();
    let mut node_start = true;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b' ' | b'\t' => {}
            b'?' if node_start => {}
            b'#' if node_start || index > 0 && bytes[index - 1].is_ascii_whitespace() => {
                return false;
            }
            b'&' | b'*' | b'!' if node_start => return false,
            b'\'' | b'"' if node_start => {
                let Some(end) = quoted_end(&node[index..]) else {
                    return false;
                };
                index += end;
                node_start = false;
                continue;
            }
            b'[' | b'{' => {
                brackets.push(if byte == b'[' { b']' } else { b'}' });
                node_start = true;
            }
            b']' | b'}' => {
                if brackets.pop() != Some(byte) {
                    return false;
                }
                if brackets.is_empty() {
                    let rest = &node[index + 1..];
                    return rest.is_empty()
                        || rest.starts_with([' ', '\t'])
                            && (rest.trim().is_empty() || rest.trim_start().starts_with('#'));
                }
                node_start = false;
            }
            b',' | b':' => node_start = true,
            _ => node_start = false,
        }
        index += 1;
    }
    false
}

fn validate_lines(text: &str) -> Result<(), &'static str> {
    let mut block_depth = None;
    for line in text.lines().filter(|line| meaningful(line)) {
        let depth = indentation(line).len();
        if block_depth.is_some_and(|block| depth > block) {
            continue;
        }
        block_depth = None;
        let mut node = line.trim();
        let mut node_depth = depth;
        let mut scalar_depth = depth;
        while let Some(item) = node
            .strip_prefix('-')
            .filter(|item| item.starts_with(char::is_whitespace))
        {
            scalar_depth = node_depth;
            node_depth += node.len() - item.trim_start().len();
            node = item.trim_start();
        }
        if node.starts_with('?') {
            return Err("explicit \"?\" keys are not supported");
        }
        if node.starts_with(['{', '[']) {
            if !flow_closes_on_line(node) {
                return Err(
                    "a \"[...]\" or \"{...}\" value must close on the same line without anchors, aliases, or tags",
                );
            }
            continue;
        }
        if node.starts_with(['&', '*', '!']) {
            return Err("YAML anchors, aliases, and tags are not supported");
        }
        if let Some((_, value)) = mapping_key(node) {
            node = value;
        } else {
            node_depth = scalar_depth;
        }
        if node.starts_with(['{', '[']) && !flow_closes_on_line(node) {
            return Err(
                "a \"[...]\" or \"{...}\" value must close on the same line without anchors, aliases, or tags",
            );
        }
        if node.starts_with(['&', '*', '!']) {
            return Err("YAML anchors, aliases, and tags are not supported");
        }
        if node.starts_with(['\'', '"']) {
            let Some(end) = quoted_end(node) else {
                return Err("a quoted value must close on the same line");
            };
            let rest = node[end..].trim_start();
            if !rest.is_empty() && !rest.starts_with('#') {
                return Err("a quoted value must close on the same line");
            }
        }
        if node.starts_with(['|', '>']) {
            block_depth = Some(node_depth);
        }
    }
    Ok(())
}

fn meaningful(line: &str) -> bool {
    !line.trim().is_empty() && !line.trim_start().starts_with('#')
}

fn indentation(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn frontmatter_user_only(text: &str) -> Result<String, &'static str> {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or("");
    if first.trim_end() != "---" {
        return Ok(format!("---\ndisable-model-invocation: true\n---\n{text}"));
    }
    let mut offset = first.len();
    for line in lines {
        if line.trim_end() == "---" {
            let block = &text[first.len()..offset];
            let indent = block
                .lines()
                .find(|line| meaningful(line))
                .map_or("", indentation);
            let block = set_block_key(block, "disable-model-invocation", "true", indent)?;
            return Ok(format!("{first}{block}{}", &text[offset..]));
        }
        offset += line.len();
    }
    Err("the frontmatter has no closing \"---\"")
}

fn set_block_key(text: &str, key: &str, value: &str, indent: &str) -> Result<String, &'static str> {
    validate_lines(text)?;
    if indent.contains('\t') {
        return Err("indentation must use spaces");
    }
    let mut output = String::new();
    let mut skipping = false;
    for line in text.split_inclusive('\n') {
        if !meaningful(line) {
            output.push_str(line);
            continue;
        }
        let depth = indentation(line).len();
        if depth == indent.len() {
            let Some((name, _)) = mapping_key(line) else {
                return Err("the top level must be a block mapping");
            };
            if line.trim_start().starts_with(['{', '[', '-', '?']) {
                return Err("the top level must be a block mapping");
            }
            skipping = name == key;
        } else if depth < indent.len() {
            return Err("inconsistent indentation");
        }
        if !skipping {
            output.push_str(line);
        }
    }
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(&format!("{indent}{key}: {value}\n"));
    Ok(output)
}

fn openai_policy_user_only(text: Option<&str>) -> Result<String, &'static str> {
    let text = text.unwrap_or("");
    validate_lines(text)?;
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    let root_indent = lines
        .iter()
        .find(|line| meaningful(line))
        .map_or("", |line| indentation(line));
    let mut policy = None;
    let mut end = lines.len();
    for (index, line) in lines.iter().enumerate() {
        if !meaningful(line) || indentation(line).len() > root_indent.len() {
            continue;
        }
        if indentation(line) != root_indent || root_indent.contains('\t') {
            return Err("inconsistent indentation");
        }
        let Some((key, value)) = mapping_key(line) else {
            return Err("openai.yaml must be a single block mapping");
        };
        if line.trim_start().starts_with(['{', '[', '-', '?']) {
            return Err("openai.yaml must be a single block mapping");
        }
        if policy.is_some() && end == lines.len() {
            end = index;
        }
        if key != "policy" {
            continue;
        }
        if policy.is_some() || (!value.is_empty() && !value.starts_with('#')) {
            return Err("\"policy\" must be a block mapping");
        }
        policy = Some(index);
    }
    let Some(start) = policy else {
        let separator = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        return Ok(format!(
            "{text}{separator}{root_indent}policy:\n{root_indent}  allow_implicit_invocation: false\n"
        ));
    };
    let block = &lines[start + 1..end];
    let default_indent = format!("{root_indent}  ");
    let indent = block
        .iter()
        .find(|line| meaningful(line))
        .map_or(default_indent.as_str(), |line| indentation(line));
    if indent.len() <= root_indent.len() || indent.contains('\t') {
        return Err("\"policy\" must contain indented keys");
    }
    let edited = set_block_key(
        &block.concat(),
        "allow_implicit_invocation",
        "false",
        indent,
    )?;
    let mut output = lines[..=start].concat();
    if !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(&edited);
    output.push_str(&lines[end..].concat());
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_plan_keeps_source_digest_and_captures_rewritten_bytes_for_apply() {
        let entries = vec![Entry {
            path: PathBuf::from("SKILL.md"),
            permissions: fs::Permissions::from_mode(0o640),
            bytes: Some(b"---\nname: review\n---\nReview carefully.\n".to_vec()),
        }];
        let skills_dir = Path::new("/room/skills");
        let source = Path::new("/provider/review");
        let target = skills_dir.join(digest(&entries, ManualSkill::Frontmatter));
        let copy = plan_entries(skills_dir, source, ManualSkill::Frontmatter, entries).unwrap();

        assert_eq!(copy.target, target);
        assert_eq!(copy.source, source);
        assert_eq!(copy.parent_dir, skills_dir);
        assert_eq!(copy.entries[0].permissions.mode(), 0o640);
        assert_eq!(
            copy.entries[0].bytes.as_deref(),
            Some(
                b"---\nname: review\ndisable-model-invocation: true\n---\nReview carefully.\n"
                    .as_slice()
            )
        );
        assert_ne!(
            copy.target,
            skills_dir.join(digest(&copy.entries, ManualSkill::Frontmatter))
        );
    }

    #[test]
    fn copy_plan_creates_missing_policy_entries_and_refuses_unusable_metadata() {
        let skills_dir = Path::new("/room/skills");
        let source = Path::new("/provider/review");
        let copy = plan_entries(skills_dir, source, ManualSkill::OpenAiPolicy, Vec::new()).unwrap();
        assert_eq!(copy.entries.len(), 2);
        assert_eq!(copy.entries[0].path, Path::new("agents"));
        assert!(copy.entries[0].bytes.is_none());
        assert_eq!(copy.entries[1].path, Path::new("agents/openai.yaml"));
        assert_eq!(
            copy.entries[1].bytes.as_deref(),
            Some(b"policy:\n  allow_implicit_invocation: false\n".as_slice())
        );

        let result = plan_entries(
            skills_dir,
            source,
            ManualSkill::OpenAiPolicy,
            vec![Entry {
                path: PathBuf::from("agents/openai.yaml"),
                permissions: fs::Permissions::from_mode(0o644),
                bytes: Some(b"policy: &shared\n  allow_implicit_invocation: true\n".to_vec()),
            }],
        );
        assert!(
            matches!(result, Err(MaterializeErr::Unusable { path, reason: SkipReason::Metadata(_) }) if path == source.join("agents/openai.yaml"))
        );
    }

    #[test]
    fn frontmatter_marker_preserves_body_and_nested_keys() {
        for header in [
            "",
            "disable-model-invocation: false\n",
            "'disable-model-invocation': false\n",
        ] {
            let text = format!(
                "---\nname: demo\n{header}metadata:\n  disable-model-invocation: false\n---\nBody\r\n"
            );
            assert_eq!(
                frontmatter_user_only(&text).unwrap(),
                "---\nname: demo\nmetadata:\n  disable-model-invocation: false\ndisable-model-invocation: true\n---\nBody\r\n"
            );
        }
        assert_eq!(
            frontmatter_user_only("Body").unwrap(),
            "---\ndisable-model-invocation: true\n---\nBody"
        );
        assert!(frontmatter_user_only("---\nname: incomplete").is_err());
        assert_eq!(
            frontmatter_user_only(
                "---\n  name: demo\n  disable-model-invocation: false\n---\nBody"
            )
            .unwrap(),
            "---\n  name: demo\n  disable-model-invocation: true\n---\nBody"
        );
    }

    #[test]
    fn openai_marker_changes_only_policy() {
        assert_eq!(
            openai_policy_user_only(None).unwrap(),
            "policy:\n  allow_implicit_invocation: false\n"
        );
        assert_eq!(
            openai_policy_user_only(Some("interface:\n  display_name: Demo")).unwrap(),
            "interface:\n  display_name: Demo\npolicy:\n  allow_implicit_invocation: false\n"
        );
        for policy in [
            "",
            "  allow_implicit_invocation: true\n",
            "  'allow_implicit_invocation': true\n",
        ] {
            let text = format!(
                "interface:\n  allow_implicit_invocation: true\npolicy:\n{policy}  extra: keep\nnext: value\n"
            );
            assert_eq!(
                openai_policy_user_only(Some(&text)).unwrap(),
                "interface:\n  allow_implicit_invocation: true\npolicy:\n  extra: keep\n  allow_implicit_invocation: false\nnext: value\n"
            );
        }
        assert_eq!(
            openai_policy_user_only(Some("policy:")).unwrap(),
            "policy:\n  allow_implicit_invocation: false\n"
        );
        assert_eq!(
            openai_policy_user_only(Some("  policy:\n    allow_implicit_invocation: true\n"))
                .unwrap(),
            "  policy:\n    allow_implicit_invocation: false\n"
        );
    }

    #[test]
    fn openai_marker_refuses_ambiguous_yaml() {
        for text in [
            "policy: {allow_implicit_invocation: true}",
            "policy: *alias",
            "policy: |\n  text\n",
            "policy: true",
            "policy:\n  - item\n",
            "policy:\npolicy:\n",
            "{policy: {allow_implicit_invocation: true}}",
            "---\npolicy:\n",
            "\"pol\\u0069cy\": {allow_implicit_invocation: true}",
        ] {
            assert!(openai_policy_user_only(Some(text)).is_err(), "{text}");
        }
    }

    #[test]
    fn markers_accept_single_line_flow_collections() {
        let fields = "requires:\n  bins: [\"sentry\"]\n  auth: true\ntools: {read: true, run: [a, \"b]\", 'c']} # note\ntags: [it's, ok!]\nitems:\n  - [a, b]\n  - {label: \"quoted\", url: https://example.test}\ninterface: {\"display_name\":\"Demo\"}\n";
        assert_eq!(
            frontmatter_user_only(&format!(
                "---\n{fields}disable-model-invocation: [x]\n---\nBody"
            ))
            .unwrap(),
            format!("---\n{fields}disable-model-invocation: true\n---\nBody")
        );
        assert_eq!(
            openai_policy_user_only(Some(fields)).unwrap(),
            format!("{fields}policy:\n  allow_implicit_invocation: false\n")
        );
        assert_eq!(
            openai_policy_user_only(Some(&format!(
                "{fields}policy:\n  allow_implicit_invocation: [x]\n"
            )))
            .unwrap(),
            format!("{fields}policy:\n  allow_implicit_invocation: false\n")
        );
    }

    #[test]
    fn markers_refuse_flow_collections_that_span_lines_or_carry_anchors() {
        for (open, close) in [('[', ']'), ('{', '}')] {
            for quote in ['\'', '"'] {
                let policy =
                    format!("policy:\n  k: {open}?{quote}x{close}\n  y: 1\nz: a{quote}{close}\n");
                assert!(openai_policy_user_only(Some(&policy)).is_err(), "{policy}");
                let frontmatter = format!(
                    "---\nk: {open}?{quote}x{close}\ndisable-model-invocation: false{quote}{close}\nz: 1\n---\nBody"
                );
                assert!(
                    frontmatter_user_only(&frontmatter).is_err(),
                    "{frontmatter}"
                );
            }
        }
        for value in [
            "[\n  \"sentry\"\n]",
            "[\"sentry\"] trailing",
            "[&a x]",
            "[*a]",
            "[!!str a]",
            "{a: *x}",
            "{\"a\":*x}",
            "{? &a key: value}",
            "[? *a : value]",
            "[\"unterminated]",
            "[a,\n  b]",
            "[a, # ]\n  b]",
            "[a}",
            "[{a: b]]",
        ] {
            let fields = format!("bins: {value}\n");
            assert!(
                frontmatter_user_only(&format!(
                    "---\n{fields}disable-model-invocation: false\n---\nBody"
                ))
                .is_err(),
                "{value}"
            );
            assert!(
                openai_policy_user_only(Some(&format!(
                    "{fields}policy:\n  allow_implicit_invocation: true\n"
                )))
                .is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn markers_refuse_multiline_quoted_scalars_with_fake_keys() {
        for quote in ['\'', '"'] {
            let text = format!(
                "interface:\n  short_description: {quote}foo\npolicy:\n  allow_implicit_invocation: true\nend: bar{quote}\n"
            );
            assert!(openai_policy_user_only(Some(&text)).is_err());
            let text = format!(
                "---\ndescription: {quote}foo\ndisable-model-invocation: false\nend: bar{quote}\n---\nBody"
            );
            assert!(frontmatter_user_only(&text).is_err());
            let text = format!(
                "interface:\n  descriptions:\n    - {quote}foo\npolicy:\n  allow_implicit_invocation: true\nend: bar{quote}\n"
            );
            assert!(openai_policy_user_only(Some(&text)).is_err());
            let text = text.replace("- ", "-\t");
            assert!(openai_policy_user_only(Some(&text)).is_err());
            let text = format!(
                "entries:\n  - description: |\n      block text\n    quoted: {quote}foo\npolicy:\n  allow_implicit_invocation: true\nend: bar{quote}\n"
            );
            assert!(openai_policy_user_only(Some(&text)).is_err());
            let text = format!(
                "entries:\n  - - |\n        block text\n    - {quote}foo\npolicy:\n  allow_implicit_invocation: true\nend: bar{quote}\n"
            );
            assert!(openai_policy_user_only(Some(&text)).is_err());
        }
    }

    #[test]
    fn markers_preserve_quoted_keys_with_colons_and_spaces() {
        let fields = "policy\u{a0}:\n  allow_implicit_invocation: true\n";
        assert_eq!(
            openai_policy_user_only(Some(fields)).unwrap(),
            format!("{fields}policy:\n  allow_implicit_invocation: false\n")
        );
        let fields = "disable-model-invocation\u{a0}: false\n";
        assert_eq!(
            frontmatter_user_only(&format!("---\n{fields}---\nBody")).unwrap(),
            format!("---\n{fields}disable-model-invocation: true\n---\nBody")
        );
        for quote in ['\'', '"'] {
            let fields = format!(
                "{quote}disable-model-invocation:extra{quote}: keep\n{quote}disable-model-invocation {quote}: keep\n"
            );
            assert_eq!(
                frontmatter_user_only(&format!("---\n{fields}---\nBody")).unwrap(),
                format!("---\n{fields}disable-model-invocation: true\n---\nBody")
            );
            let fields = format!(
                "{quote}policy:extra{quote}: keep\npolicy:\n  {quote}allow_implicit_invocation:extra{quote}: keep\n"
            );
            assert_eq!(
                openai_policy_user_only(Some(&fields)).unwrap(),
                format!("{fields}  allow_implicit_invocation: false\n")
            );
        }
    }

    #[test]
    fn markers_refuse_anchors_before_removing_alias_targets() {
        for block in [
            "disable-model-invocation: &flag false\ncustom: *flag\n",
            "disable-model-invocation:\n  nested: &flag false\ncustom: *flag\n",
        ] {
            assert!(frontmatter_user_only(&format!("---\n{block}---\n")).is_err());
        }
        for text in [
            "policy:\n  allow_implicit_invocation: &flag true\ncustom: *flag\n",
            "policy:\n  allow_implicit_invocation:\n    nested: &flag true\ncustom: *flag\n",
            "policy:\n  allow_implicit_invocation: !!bool &flag true\ncustom: *flag\n",
            "policy:\n  allow_implicit_invocation: {nested: &flag true}\ncustom: *flag\n",
        ] {
            assert!(openai_policy_user_only(Some(text)).is_err(), "{text}");
        }
    }

    #[test]
    fn markers_preserve_descriptions_without_interpreting_scalar_content() {
        for description in [
            "It's a user's tool\n",
            "'It''s a user''s tool' # keep\n",
            "\"It's a \\\"quoted\\\" tool\"\n",
            "|-\n  It's an unclosed \"quote\n  policy:\n    allow_implicit_invocation: true\n  &flag *alias\n",
            ">+\n  'unclosed quote\n  disable-model-invocation: false\n",
        ] {
            let fields = format!("name: demo\ndescription: {description}");
            assert_eq!(
                frontmatter_user_only(&format!("---\n{fields}---\nBody")).unwrap(),
                format!("---\n{fields}disable-model-invocation: true\n---\nBody")
            );
            assert_eq!(
                openai_policy_user_only(Some(&fields)).unwrap(),
                format!("{fields}policy:\n  allow_implicit_invocation: false\n")
            );
        }
        let text = "policy:\n  description: |\n    allow_implicit_invocation: true\n    \"unclosed quote\n  allow_implicit_invocation: true\n";
        assert_eq!(
            openai_policy_user_only(Some(text)).unwrap(),
            "policy:\n  description: |\n    allow_implicit_invocation: true\n    \"unclosed quote\n  allow_implicit_invocation: false\n"
        );
    }

    #[test]
    fn skill_digest_covers_content_kind_and_permissions() {
        let mut entries = vec![Entry {
            path: "SKILL.md".into(),
            permissions: fs::Permissions::from_mode(0o644),
            bytes: Some(b"body".to_vec()),
        }];
        let original = digest(&entries, ManualSkill::Frontmatter);
        assert_eq!(original, digest(&entries, ManualSkill::Frontmatter));
        assert_ne!(original, digest(&entries, ManualSkill::OpenAiPolicy));
        entries[0].bytes = Some(b"changed".to_vec());
        assert_ne!(original, digest(&entries, ManualSkill::Frontmatter));
        entries[0].bytes = Some(b"body".to_vec());
        entries[0].permissions = fs::Permissions::from_mode(0o755);
        assert_ne!(original, digest(&entries, ManualSkill::Frontmatter));
    }

    #[test]
    fn a_confined_copy_leaves_out_a_link_out_of_its_skill_directory() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let outside = base.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("big"), "outside").unwrap();
        let skill = base.join("skill");
        fs::create_dir_all(skill.join("own")).unwrap();
        fs::write(skill.join("SKILL.md"), "---\nname: skill\n---\nSkill.\n").unwrap();
        fs::write(skill.join("own/file"), "own").unwrap();
        std::os::unix::fs::symlink(&outside, skill.join("data")).unwrap();
        std::os::unix::fs::symlink("own/file", skill.join("alias")).unwrap();
        let paths = |confined| {
            plan(
                &base.join("state"),
                &skill,
                ManualSkill::Frontmatter,
                confined,
            )
            .unwrap_or_else(|_| panic!("the skill copies"))
            .entries
            .into_iter()
            .map(|entry| entry.path)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            paths(true),
            [
                PathBuf::from("SKILL.md"),
                PathBuf::from("alias"),
                PathBuf::from("own"),
                PathBuf::from("own/file"),
            ],
            "a link inside the skill stays, and the tree data names stays out of the copy"
        );
        assert!(paths(false).contains(&PathBuf::from("data/big")));
    }
}
