use super::*;

#[test]
fn slugifies_headings_like_github() {
    assert_eq!(slugify("Sidebar Rendering"), "sidebar-rendering");
    assert_eq!(
        slugify("`config.toml` Per Machine"),
        "configtoml-per-machine"
    );
    assert_eq!(slugify("Sidecars And Privacy"), "sidecars-and-privacy");
}

#[test]
fn strip_md_links_keeps_visible_text() {
    assert_eq!(
        strip_md_links("`crates/rimz` — [local contract](./crates/rimz/AGENTS.md)"),
        "`crates/rimz` — local contract"
    );
    assert_eq!(strip_md_links("no links here"), "no links here");
}

#[test]
fn link_targets_skip_external_and_titles() {
    let line = "see [a](./a.md#x) and [b](../b.md) and [c](https://example.com)";
    assert_eq!(link_targets_in_line(line), vec!["./a.md#x", "../b.md"]);
}

#[test]
fn link_targets_skip_code_spans() {
    let line = "write `[Hooks](#missing)` or ``[a](`x`)`` beside [real](./r.md), not ` [b](./b.md)";
    assert_eq!(link_targets_in_line(line), vec!["./r.md", "./b.md"]);
}

#[test]
fn heading_slugs_skip_fenced_code_and_tags() {
    let doc = "# Title\n```sh\n# not a heading\n```\n#tag\n## Real Heading\n";
    let slugs = heading_slugs(doc);
    assert!(slugs.contains("title"));
    assert!(slugs.contains("real-heading"));
    assert!(!slugs.contains("not-a-heading"));
    assert!(!slugs.contains("tag"));
}

#[test]
fn heading_slugs_numbers_only_real_repeats() {
    let single = heading_slugs("## Hooks\n");
    let repeated = heading_slugs("## Hooks\n## Hooks\n## Hooks\n");
    assert_eq!(
        vec![
            ("single: hooks", single.contains("hooks")),
            ("single: hooks-1", single.contains("hooks-1")),
            ("repeated: hooks", repeated.contains("hooks")),
            ("repeated: hooks-1", repeated.contains("hooks-1")),
            ("repeated: hooks-2", repeated.contains("hooks-2")),
            ("repeated: hooks-3", repeated.contains("hooks-3")),
        ],
        vec![
            ("single: hooks", true),
            ("single: hooks-1", false),
            ("repeated: hooks", true),
            ("repeated: hooks-1", true),
            ("repeated: hooks-2", true),
            ("repeated: hooks-3", false),
        ],
    );
}
