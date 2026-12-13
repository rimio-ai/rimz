use std::path::Path;

use super::{AgentFrontmatter, IdleCompact, IdleCompactParseError, parse};

#[test]
fn idle_compact_frontmatter_reads_integer_false_and_refuses_null() {
    let path = Path::new("probe.md");

    let int_fm: AgentFrontmatter =
        parse(path, "idle-compact: 120000\n").expect("plain integer idle-compact must parse");
    let text_fm: AgentFrontmatter =
        parse(path, "idle-compact: '120000'\n").expect("quoted text idle-compact must parse");
    assert_eq!(int_fm.idle_compact, Some(IdleCompact::Tokens(120_000)));
    assert_eq!(int_fm.idle_compact, text_fm.idle_compact);

    let false_fm: AgentFrontmatter =
        parse(path, "idle-compact: false\n").expect("boolean false idle-compact must parse");
    assert_eq!(false_fm.idle_compact, Some(IdleCompact::Off));

    let null_err = parse::<AgentFrontmatter>(path, "idle-compact:\n")
        .expect_err("null idle-compact must be refused");
    assert_eq!(
        null_err.message,
        format!("malformed frontmatter at line 2, column 13: {IdleCompactParseError}")
    );
}
