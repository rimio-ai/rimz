use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};

const SNIPPET_MAX_CHARS: usize = 72;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigFileDiagnosis {
    path: PathBuf,
    line: Option<usize>,
    snippet: Option<String>,
    problem: String,
    fix: String,
    raw_message: String,
}

impl ConfigFileDiagnosis {
    pub(crate) fn from_toml_edit(path: &Path, text: &str, error: &toml_edit::TomlError) -> Self {
        Self::build(path, text, error.message(), error.span())
    }

    pub(crate) fn from_toml_de(path: &Path, text: &str, error: &toml::de::Error) -> Self {
        Self::build(path, text, error.message(), error.span())
    }

    pub(crate) fn spanless(path: &Path, message: impl Into<String>) -> Self {
        Self::build(path, "", &message.into(), None)
    }

    fn build(path: &Path, text: &str, message: &str, span: Option<Range<usize>>) -> Self {
        let source = span
            .as_ref()
            .and_then(|span| source_location(text, span.start));
        let line = source.as_ref().map(|(line, _)| *line);
        let snippet = source.and_then(|(_, snippet)| snippet);
        let duplicate = (message.contains("duplicate key") || message.contains("duplicate table"))
            .then(|| {
                span.as_ref()
                    .and_then(|span| duplicate_target_at_span(text, span))
            })
            .flatten();
        let shown_path = crate::packs::one_line(&path.display().to_string());
        let location =
            line.map_or_else(|| shown_path.clone(), |line| format!("{shown_path}:{line}"));
        let (problem, fix) = match duplicate {
            Some(DuplicateTarget::Key(key)) => {
                let key = crate::packs::one_line(&key);
                (
                    format!("`{key}` is defined more than once in the same table"),
                    format!("remove the extra `{key}` at {location}, then re-run"),
                )
            }
            Some(DuplicateTarget::Table(header)) => {
                let header = crate::packs::one_line(&header);
                (
                    format!("`[{header}]` is already defined"),
                    format!(
                        "merge or remove the duplicate `[{header}]` at {location}, then re-run"
                    ),
                )
            }
            None => (
                crate::packs::one_line(&first_line(message)),
                format!("correct {location}, then re-run"),
            ),
        };
        Self {
            path: path.to_path_buf(),
            line,
            snippet,
            problem,
            fix,
            raw_message: message.to_owned(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    pub(crate) fn line(&self) -> Option<usize> {
        self.line
    }

    #[cfg(test)]
    pub(crate) fn problem(&self) -> &str {
        &self.problem
    }

    pub fn fix(&self) -> &str {
        &self.fix
    }

    pub(super) fn raw_message(&self) -> &str {
        &self.raw_message
    }

    pub fn summary(&self) -> String {
        self.line.map_or_else(
            || self.problem.clone(),
            |line| format!("line {line}: {}", self.problem),
        )
    }
}

impl fmt::Display for ConfigFileDiagnosis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let (Some(line), Some(snippet)) = (self.line, self.snippet.as_deref()) {
            let width = line.to_string().len();
            writeln!(f, "{line:>width$} | {snippet}")?;
            writeln!(f, "{:>width$} | {}", "", self.problem)?;
        } else {
            writeln!(f, "{}", self.summary())?;
        }
        write!(f, "fix: {}", self.fix)
    }
}

impl std::error::Error for ConfigFileDiagnosis {}

fn first_line(message: &str) -> String {
    message.lines().next().unwrap_or(message).trim().to_owned()
}

fn source_location(text: &str, offset: usize) -> Option<(usize, Option<String>)> {
    if offset > text.len() || !text.is_char_boundary(offset) {
        return None;
    }
    let before = &text[..offset];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let start = before.rfind('\n').map_or(0, |index| index + 1);
    let end = text[offset..]
        .find('\n')
        .map_or(text.len(), |index| offset + index);
    let snippet = text.get(start..end)?.trim();
    Some((
        line,
        (!snippet.is_empty()).then(|| truncate_snippet(&crate::packs::one_line(snippet))),
    ))
}

fn truncate_snippet(snippet: &str) -> String {
    if snippet.chars().count() <= SNIPPET_MAX_CHARS {
        return snippet.to_owned();
    }
    snippet
        .chars()
        .take(SNIPPET_MAX_CHARS - 1)
        .chain(std::iter::once('…'))
        .collect()
}

enum DuplicateTarget {
    Key(String),
    Table(String),
}

fn duplicate_target_at_span(text: &str, span: &Range<usize>) -> Option<DuplicateTarget> {
    if span.start <= text.len() && text.is_char_boundary(span.start) {
        let start = text[..span.start].rfind('\n').map_or(0, |index| index + 1);
        let end = text[span.start..]
            .find('\n')
            .map_or(text.len(), |index| span.start + index);
        let line = text.get(start..end)?.trim();
        if line.starts_with('[')
            && !line.starts_with("[[")
            && let Some(header) = parse_table_header(line)
        {
            return Some(DuplicateTarget::Table(header));
        }
    }
    key_at_span(text, span).map(DuplicateTarget::Key)
}

fn parse_table_header(line: &str) -> Option<String> {
    let doc = format!("{line}\n").parse::<toml_edit::DocumentMut>().ok()?;
    let mut segments = Vec::new();
    let mut table = doc.as_table();
    loop {
        if table.len() != 1 {
            return None;
        }
        let (key, item) = table.iter().next()?;
        segments.push(key.to_owned());
        let next = item.as_table()?;
        if next.is_empty() {
            break;
        }
        table = next;
    }
    (!segments.is_empty()).then(|| {
        segments
            .into_iter()
            .map(|segment| toml_edit::Key::new(segment).to_string())
            .collect::<Vec<_>>()
            .join(".")
    })
}

fn key_at_span(text: &str, span: &Range<usize>) -> Option<String> {
    let raw = text.get(span.clone())?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(parsed) = raw.parse::<toml_edit::Key>() {
        return Some(parsed.get().to_owned());
    }
    Some(raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use toml_edit::DocumentMut;

    #[test]
    fn duplicate_key_names_the_second_key_and_fix() {
        let text = "[resume]\nauto_continue = false\nauto_continue = true\n";
        let error = text.parse::<DocumentMut>().expect_err("duplicate key");

        let diagnosis =
            ConfigFileDiagnosis::from_toml_edit(Path::new("/tmp/config.toml"), text, &error);

        assert_eq!(diagnosis.line(), Some(3));
        assert_eq!(
            diagnosis.problem(),
            "`auto_continue` is defined more than once in the same table"
        );
        assert_eq!(
            diagnosis.fix(),
            "remove the extra `auto_continue` at /tmp/config.toml:3, then re-run"
        );
        assert_eq!(
            diagnosis.to_string(),
            "3 | auto_continue = true\n  | `auto_continue` is defined more than once in the same table\nfix: remove the extra `auto_continue` at /tmp/config.toml:3, then re-run"
        );
    }

    #[test]
    fn syntax_error_keeps_the_parser_problem_and_computes_the_line() {
        let text = "valid = true\nbroken = [\n";
        let error = toml::from_str::<toml::Value>(text).expect_err("syntax error");

        let diagnosis = ConfigFileDiagnosis::from_toml_de(Path::new("settings.toml"), text, &error);

        assert_eq!(diagnosis.line(), Some(2));
        assert_eq!(diagnosis.problem(), error.message());
        assert_eq!(diagnosis.fix(), "correct settings.toml:2, then re-run");
    }

    #[test]
    fn long_snippets_are_valid_utf8_and_bounded() {
        let text = format!("key = \"{}\" nope\n", "é".repeat(80));
        let error = toml::from_str::<toml::Value>(&text).expect_err("syntax error");

        let diagnosis = ConfigFileDiagnosis::from_toml_de(Path::new("config.toml"), &text, &error);
        let snippet = diagnosis.snippet.expect("snippet");

        assert_eq!(snippet.chars().count(), SNIPPET_MAX_CHARS);
        assert!(snippet.ends_with('…'));
    }

    #[test]
    fn spanless_diagnosis_has_a_path_only_fix() {
        let diagnosis = ConfigFileDiagnosis::spanless(
            Path::new(".rimz/config.toml"),
            "invalid type: string, expected a table",
        );

        assert_eq!(diagnosis.line(), None);
        assert_eq!(
            diagnosis.summary(),
            "invalid type: string, expected a table"
        );
        assert_eq!(
            diagnosis.to_string(),
            "invalid type: string, expected a table\nfix: correct .rimz/config.toml, then re-run"
        );
    }

    #[test]
    fn blank_or_eof_line_display_keeps_line_number() {
        for (text, offset) in [("a = 1\n   \n", 7), ("a = 1\n", 6)] {
            let diagnosis = ConfigFileDiagnosis::build(
                Path::new("/tmp/config.toml"),
                text,
                "unexpected end of input",
                Some(offset..offset),
            );

            assert_eq!(diagnosis.line(), Some(2));
            assert!(diagnosis.snippet.is_none(), "{diagnosis:?}");
            assert_eq!(
                diagnosis.to_string(),
                "line 2: unexpected end of input\nfix: correct /tmp/config.toml:2, then re-run"
            );
        }
    }

    #[test]
    fn duplicate_quoted_key_unescapes_and_duplicate_table_avoids_same_table_wording() {
        let quoted = "[resume]\n\"a\\\"b\" = 1\n\"a\\\"b\" = 2\n";
        let error = quoted.parse::<DocumentMut>().expect_err("duplicate quoted");
        let diagnosis =
            ConfigFileDiagnosis::from_toml_edit(Path::new("/tmp/config.toml"), quoted, &error);
        assert_eq!(
            diagnosis.problem(),
            "`a\"b` is defined more than once in the same table"
        );
        assert_eq!(
            diagnosis.fix(),
            "remove the extra `a\"b` at /tmp/config.toml:3, then re-run"
        );

        let dup_table = "[resume]\na = 1\n[resume]\nb = 2\n";
        let error = dup_table
            .parse::<DocumentMut>()
            .expect_err("duplicate table");
        let diagnosis =
            ConfigFileDiagnosis::from_toml_edit(Path::new("/tmp/config.toml"), dup_table, &error);
        assert!(
            !diagnosis.problem().contains("in the same table"),
            "dup table problem: {} (raw: {})",
            diagnosis.problem(),
            diagnosis.raw_message()
        );
        assert!(
            diagnosis.problem().contains("[resume]"),
            "dup table problem: {}",
            diagnosis.problem()
        );

        let dup_nested = "[a.b]\nx = 1\n[a.b]\ny = 2\n";
        let error = dup_nested
            .parse::<DocumentMut>()
            .expect_err("duplicate nested table");
        let diagnosis =
            ConfigFileDiagnosis::from_toml_edit(Path::new("/tmp/config.toml"), dup_nested, &error);
        assert!(
            !diagnosis.problem().contains("in the same table")
                && diagnosis.problem().contains("[a.b]"),
            "dup nested problem: {} (raw: {})",
            diagnosis.problem(),
            diagnosis.raw_message()
        );
    }

    #[test]
    fn diagnosis_escapes_control_characters_in_snippet_problem_and_fix() {
        let text = "key = \"\x1b[31m\" nope\n";
        let error = toml::from_str::<toml::Value>(text).expect_err("syntax error");
        let diagnosis = ConfigFileDiagnosis::from_toml_de(Path::new("config.toml"), text, &error);
        let rendered = diagnosis.to_string();
        assert!(!rendered.contains('\x1b'), "{rendered:?}");
        assert!(!rendered.contains('\r'), "{rendered:?}");

        let spanless =
            ConfigFileDiagnosis::spanless(Path::new("bad\x1b.toml"), "boom\x1b[31m\r\nsecond");
        let rendered = spanless.to_string();
        assert!(!rendered.contains('\x1b'), "{rendered:?}");
        assert!(!rendered.contains('\r'), "{rendered:?}");
    }
}
