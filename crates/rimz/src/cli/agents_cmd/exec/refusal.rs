use std::process::ExitStatus;

use rimz::config::AccountsConfig;
use rimz::ids::{AgentKind, LoginKey, LoginName};
use unicode_width::UnicodeWidthStr as _;

const MAX_REASON_CHARS: usize = 280;

pub(super) fn bounded(reason: &str) -> String {
    let line = super::hold_screen::sanitize_single_line(reason);
    match line.char_indices().nth(MAX_REASON_CHARS) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

pub(super) fn actor(
    kind: &AgentKind,
    login: Option<&LoginName>,
    accounts: &AccountsConfig,
) -> String {
    let product = crate::cli::render::palette::identity_name(kind.as_str());
    let account = match login.filter(|name| !name.is_default()) {
        Some(name) => {
            let key = LoginKey {
                kind: kind.clone(),
                name: name.clone(),
            };
            accounts.label(&key).unwrap_or(name.as_str())
        }
        None if accounts.named(kind).is_some_and(|named| !named.is_empty()) => "default",
        None => return product,
    };
    format!("{product} ({account})")
}

pub(super) fn describe(
    actor: &str,
    tail: Option<&str>,
    cols: Option<usize>,
    status: &ExitStatus,
) -> String {
    let screen = tail.map(|tail| lines_since_waking(tail, cols));
    let screen = screen.as_deref().unwrap_or_default();
    if status.code() == Some(rimz::agents::capabilities::SESSION_STEP_REFUSED)
        && let Some(reason) = step_refusal(screen)
    {
        return bounded(&reason);
    }
    if let Some(words) = last_words(screen) {
        return format!("{actor} refused: \"{}\"", bounded(&words));
    }
    match status.code() {
        Some(code) => format!("{actor} exited with code {code} before resuming"),
        None => format!("{actor} exited on a signal before resuming"),
    }
}

pub(super) fn has_words(tail: Option<&str>, cols: Option<usize>) -> bool {
    tail.is_some_and(|tail| last_words(&lines_since_waking(tail, cols)).is_some())
}

fn lines_since_waking(tail: &str, cols: Option<usize>) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut wraps = false;
    for row in tail.lines() {
        match lines.last_mut() {
            Some(line) if wraps && !row.is_empty() => line.push_str(row),
            _ => lines.push(row.to_owned()),
        }
        wraps = cols == Some(row.width());
    }
    let lines: Vec<String> = lines.iter().map(|line| line.trim().to_owned()).collect();
    let start = lines
        .iter()
        .rposition(|line| line.ends_with(" is waking") || line.starts_with("resuming its "))
        .map_or(0, |waking| waking + 1);
    lines[start..].to_vec()
}

fn step_refusal(screen: &[String]) -> Option<String> {
    screen
        .iter()
        .rev()
        .find_map(|line| line.strip_prefix("rimz: "))
        .map(str::to_owned)
}

fn last_words(screen: &[String]) -> Option<String> {
    screen
        .rsplit(|line| line.is_empty() || line.starts_with("rimz: "))
        .find(|paragraph| !paragraph.is_empty())
        .map(|paragraph| paragraph.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt as _;

    const WAKING: &str = "\n   ❄  otter is waking\n      resuming its claude session…\n\n\n";

    #[test]
    fn describe_quotes_the_last_paragraph_after_the_waking_block() {
        let failed = ExitStatus::from_raw(1 << 8);
        let describe = |tail: &str, cols| describe("Claude (secondary)", Some(tail), cols, &failed);
        for (screen, words) in [
            ("login expired\n", "login expired"),
            (
                "starting…\n\n  token expired\n  log in again\n",
                "token expired log in again",
            ),
            (
                "rimz: alias fast resolves to o4-mini\nERROR: No saved session\nRun `codex resume`\n",
                "ERROR: No saved session Run `codex resume`",
            ),
        ] {
            assert_eq!(
                describe(&format!("an old frame\n{WAKING}{screen}"), Some(80)),
                format!("Claude (secondary) refused: \"{words}\"")
            );
        }
        assert_eq!(
            describe("login expired", None),
            "Claude (secondary) refused: \"login expired\""
        );
        assert_eq!(
            describe(&format!("an old frame\n{WAKING}"), Some(80)),
            "Claude (secondary) exited with code 1 before resuming"
        );
    }

    #[test]
    fn a_screen_has_words_once_the_provider_has_written_some() {
        for (screen, drawn) in [
            ("", false),
            ("rimz: alias fast resolves to o4-mini\n\n", false),
            ("login expired\n", true),
        ] {
            let tail = format!("an old frame\n{WAKING}{screen}");
            assert_eq!(has_words(Some(&tail), Some(80)), drawn, "{screen:?}");
        }
        assert!(!has_words(None, Some(80)));
    }

    #[test]
    fn describe_gives_the_reason_the_session_step_refused() {
        let refused = ExitStatus::from_raw(rimz::agents::capabilities::SESSION_STEP_REFUSED << 8);
        assert_eq!(
            describe(
                "Claude",
                Some("rimz: a notice\nrimz: cannot find `cla\nude` on PATH\n"),
                Some(22),
                &refused,
            ),
            "cannot find `claude` on PATH"
        );
    }

    #[test]
    fn describe_joins_the_rows_a_narrow_pane_wrapped() {
        let failed = ExitStatus::from_raw(1 << 8);
        for (rows, words) in [
            ("unavailab\nle right\nnow", "unavailable right now"),
            ("not right\n now", "not right now"),
        ] {
            assert_eq!(
                describe("Claude", Some(rows), Some(9), &failed),
                format!("Claude refused: \"{words}\"")
            );
        }
    }

    #[test]
    fn describe_and_bounded_keep_a_long_reason_short() {
        let long = "word ".repeat(200);
        let status = ExitStatus::from_raw(9);
        let refusal = describe("Claude", Some(&long), None, &status);
        assert!(refusal.ends_with("word…\""), "{refusal}");
        assert!(refusal.chars().count() < MAX_REASON_CHARS + 25, "{refusal}");
        assert_eq!(bounded("a\nb\u{1b}[2J"), r"a; b\u{1b}[2J");
        assert_eq!(
            describe("Claude", None, None, &status),
            "Claude exited on a signal before resuming"
        );
    }

    #[test]
    fn actor_names_the_account_when_the_provider_has_named_ones() {
        let claude = AgentKind::new_unchecked("claude");
        let mut accounts = AccountsConfig::default();
        assert_eq!(actor(&claude, None, &accounts), "Claude");
        let name = |name: &str| name.parse::<LoginName>().unwrap();
        accounts.claude.insert(name("work"), Default::default());
        accounts.claude.insert(
            name("team"),
            rimz::config::NamedAccount {
                label: Some("secondary".to_owned()),
                ..Default::default()
            },
        );
        for (login, shown) in [
            (None, "Claude (default)"),
            (Some(name("work")), "Claude (work)"),
            (Some(name("team")), "Claude (secondary)"),
        ] {
            assert_eq!(actor(&claude, login.as_ref(), &accounts), shown);
        }
    }
}
