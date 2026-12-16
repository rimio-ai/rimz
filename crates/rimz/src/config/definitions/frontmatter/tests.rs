use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde::de::IgnoredAny;

use super::{
    AgentFrontmatter, EnvScalar, IdleCompact, IdleCompactParseError, TeamFrontmatter,
    blank_as_empty, from_yaml, has_key, parse, parse_options, probe_name_in_bytes, span_slice,
};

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

#[test]
fn serde_saphyr_3_1_0_reads_plain_scalars_as_text_into_string_and_yaml_1_1_booleans_into_untagged_and_any()
 {
    #[derive(Deserialize)]
    struct TextDoc {
        value: String,
    }

    #[derive(Debug, PartialEq, Eq, Deserialize)]
    #[serde(untagged)]
    enum BoolOrText {
        Bool(bool),
        Text(String),
    }

    for (yaml, expected) in [
        ("value: true\n", "true"),
        ("value: on\n", "on"),
        ("value: 1.5\n", "1.5"),
    ] {
        let doc: TextDoc = from_yaml(yaml).expect("String target must read plain scalar as text");
        assert_eq!(doc.value, expected, "{yaml:?}");
    }

    let fm: AgentFrontmatter = parse(
        Path::new("probe.md"),
        "description: true\nmodel: on\neffort: 1.5\n",
    )
    .expect("AgentFrontmatter String fields must accept plain scalars");
    assert_eq!(fm.description.as_deref(), Some("true"));
    assert_eq!(fm.model.as_deref(), Some("on"));
    assert_eq!(fm.effort.as_deref(), Some("1.5"));

    for (word, expected) in [
        ("yes", true),
        ("no", false),
        ("on", true),
        ("off", false),
        ("y", true),
        ("n", false),
    ] {
        let untagged: BoolOrText = from_yaml(word).expect("untagged enum must deserialize");
        assert_eq!(untagged, BoolOrText::Bool(expected), "untagged {word:?}");
        let any: EnvScalar = from_yaml(word).expect("EnvScalar visitor must deserialize");
        assert!(matches!(any, EnvScalar::Bool), "deserialize_any {word:?}");
    }

    let idle_off: AgentFrontmatter =
        parse(Path::new("probe.md"), "idle-compact: off\n").expect("bare off must parse");
    assert_eq!(idle_off.idle_compact, Some(IdleCompact::Off));
    assert!(parse::<AgentFrontmatter>(Path::new("probe.md"), "idle-compact: on\n").is_err());
}

#[test]
fn serde_saphyr_3_1_0_refuses_null_for_vec_unless_wrapped_by_blank_as_empty() {
    #[derive(Deserialize)]
    struct PlainVec {
        #[expect(dead_code)]
        items: Vec<String>,
    }

    #[derive(Deserialize)]
    struct BlankVec {
        #[serde(deserialize_with = "blank_as_empty")]
        items: Vec<String>,
    }

    for yaml in ["items: null\n", "items:\n"] {
        assert!(from_yaml::<PlainVec>(yaml).is_err(), "{yaml:?}");
        let blank: BlankVec = from_yaml(yaml).expect("blank_as_empty must accept null");
        assert!(blank.items.is_empty(), "{yaml:?}");
    }

    let fm: AgentFrontmatter = parse(Path::new("probe.md"), "skills:\nsubagents: null\n")
        .expect("list fields must read blank and null as empty");
    assert_eq!(fm.skills, Some(Vec::new()));
    assert_eq!(fm.subagents, Some(Vec::new()));
}

#[test]
fn serde_saphyr_3_1_0_refuses_quoted_booleans_for_bool_fields() {
    let path = Path::new("probe.md");

    for yaml in ["empty-dir: \"true\"\n", "model-reminder: 'false'\n"] {
        let err = parse::<AgentFrontmatter>(path, yaml).expect_err("quoted boolean must refuse");
        assert!(
            err.message.starts_with("malformed frontmatter")
                && err.message.contains("invalid boolean"),
            "{yaml:?}: {}",
            err.message
        );
    }

    for (word, expected) in [
        ("true", true),
        ("false", false),
        ("yes", true),
        ("no", false),
    ] {
        let fm: AgentFrontmatter = parse(
            path,
            &format!("empty-dir: {word}\nmodel-reminder: {word}\n"),
        )
        .unwrap_or_else(|err| panic!("unquoted {word:?} failed: {}", err.message));
        assert_eq!(fm.empty_dir, Some(expected), "{word:?}");
        assert_eq!(fm.model_reminder, Some(expected), "{word:?}");
    }
}

#[test]
fn serde_saphyr_3_1_0_routes_leading_zero_over_range_and_tagged_floats_through_float_visitor() {
    let parse_scalar = |raw: &str| {
        let yaml = format!("k: {raw}\n");
        let mut map: BTreeMap<String, serde_saphyr::Spanned<EnvScalar>> =
            from_yaml(&yaml).unwrap_or_else(|err| panic!("{raw:?} failed: {err}"));
        let spanned = map.remove("k").expect("key k");
        let slice = span_slice(&yaml, spanned.defined).map(str::to_owned);
        (spanned.value, slice)
    };

    for raw in [
        "0",
        "-9223372036854775808",
        "18446744073709551615",
        "18446744073709551616",
        "-9223372036854775809",
    ] {
        let (scalar, slice) = parse_scalar(raw);
        assert!(matches!(scalar, EnvScalar::Int), "{raw:?}");
        assert_eq!(slice.as_deref(), Some(raw), "{raw:?}");
    }

    for raw in ["007", "-007", "+007", "00"] {
        let (scalar, slice) = parse_scalar(raw);
        assert!(matches!(scalar, EnvScalar::Float), "{raw:?}");
        assert_eq!(slice.as_deref(), Some(raw), "{raw:?}");
    }

    for raw in [
        "340282366920938463463374607431768211456",
        "-170141183460469231731687303715884105729",
    ] {
        let (scalar, slice) = parse_scalar(raw);
        assert!(matches!(scalar, EnvScalar::Float), "{raw:?}");
        assert_eq!(slice.as_deref(), Some(raw), "{raw:?}");
    }

    let (tagged, tagged_slice) = parse_scalar("!!float 1");
    assert!(matches!(tagged, EnvScalar::Float));
    assert_eq!(tagged_slice.as_deref(), Some("1"));
}

#[test]
fn serde_saphyr_3_1_0_non_finite_and_overflow_floats_require_passthrough_for_ignored_any() {
    for yaml in [
        "env:\n  BAD: .inf\n",
        "env:\n  BAD: .nan\n",
        "env:\n  BAD: 1e999\n",
    ] {
        assert!(
            serde_saphyr::from_str::<BTreeMap<String, IgnoredAny>>(yaml).is_err(),
            "default options should reject {yaml:?}"
        );
        assert!(
            serde_saphyr::from_str_with_options::<BTreeMap<String, IgnoredAny>>(
                yaml,
                parse_options()
            )
            .is_ok(),
            "parse_options should accept {yaml:?}"
        );
        assert!(
            from_yaml::<BTreeMap<String, IgnoredAny>>(yaml).is_ok(),
            "from_yaml should accept {yaml:?}"
        );
    }
}

#[test]
fn serde_saphyr_3_1_0_bare_message_escapes_control_chars_without_trailing_location() {
    let err = parse::<AgentFrontmatter>(Path::new("probe.md"), "mode: \"bad\\x1bval\"\n")
        .expect_err("unknown mode with control char must refuse");
    assert!(
        !err.message.chars().any(char::is_control),
        "raw control character leaked: {:?}",
        err.message
    );
    assert_eq!(
        err.message,
        "malformed frontmatter at line 2, column 7: unknown variant `bad\\u{1b}val`, expected one of `auto`, `auto-approve`, `ask`, `yolo`, `plan`"
    );
}

#[test]
fn serde_saphyr_3_1_0_retired_key_mapping_coerces_non_null_scalar_keys_and_refuses_null_or_complex_keys()
 {
    let path = Path::new("probe.md");
    let generic =
        "`agent:` was replaced by `harness:` (provider runtime) and `extends:` (parent profile)";

    for (yaml, reason) in [
        ("agent:\n  1: a\n", generic),
        ("agent:\n  true: a\n", generic),
        (
            "agent:\n  null: a\n",
            "cannot deserialize null into string; use Option<String>",
        ),
        ("agent:\n  [1]: a\n", "expected string scalar"),
        ("agent:\n  {a: 1}: b\n", "expected string scalar"),
    ] {
        let err =
            parse::<AgentFrontmatter>(path, yaml).expect_err("retired agent mapping must refuse");
        assert_eq!(
            err.message,
            format!("malformed frontmatter at line 3, column 3: {reason}"),
            "{yaml:?}"
        );
    }
}

#[test]
fn serde_saphyr_3_1_0_has_key_sees_declared_null_key() {
    assert!(has_key("env:\n", "env"));
    assert!(has_key("env: null\n", "env"));
    assert!(!has_key("harness: pi\n", "env"));
}

#[test]
fn serde_saphyr_3_1_0_strip_hidden_expected_fields_only_filters_unknown_field_errors() {
    let path = Path::new("probe.md");

    for (yaml, advice) in [
        (
            "agent: \"expected one of foo, agent\"\n",
            "`agent:` was replaced; write `extends: expected one of foo, agent`",
        ),
        (
            "agent: \"expected one of foo, meka\"\n",
            "`agent:` was replaced; write `extends: expected one of foo, meka`",
        ),
    ] {
        let err = parse::<AgentFrontmatter>(path, yaml).expect_err("retired agent key must refuse");
        assert_eq!(
            err.message,
            format!("malformed frontmatter at line 2, column 8: {advice}"),
            "{yaml:?}"
        );
    }

    let role_err = parse::<TeamFrontmatter>(
        path,
        "roles:\n  - profile: dev\n    agent: \"expected one of foo, agent\"\n",
    )
    .err()
    .expect("retired role agent key must refuse");
    assert_eq!(
        role_err.message,
        "malformed frontmatter at line 4, column 12: role key `agent:` was replaced; write `profile: expected one of foo, agent`"
    );

    let unknown_agent = parse::<AgentFrontmatter>(path, "modle: sonnet\n")
        .expect_err("unknown profile field must refuse");
    let agent_list = unknown_agent
        .message
        .strip_prefix(
            "malformed frontmatter at line 2, column 1: unknown field `modle`, expected one of ",
        )
        .unwrap_or_else(|| {
            panic!(
                "unexpected unknown-field error: {:?}",
                unknown_agent.message
            )
        });
    let agent_fields: Vec<&str> = agent_list.split(", ").collect();
    assert!(agent_fields.contains(&"`harness`") && agent_fields.contains(&"`extends`"));
    assert!(!agent_fields.contains(&"`agent`") && !agent_fields.contains(&"`meka`"));

    let unknown_aliased_role = parse::<TeamFrontmatter>(
        path,
        "roles:\n  - profile: dev\n    signals:\n      - signal: ci.failed\n        match: &bad\n          mystery: \"true\"\n  - *bad\n",
    )
    .err()
    .expect("unknown field in aliased role must refuse");
    let role_list = unknown_aliased_role
        .message
        .split_once("unknown field `mystery`, expected one of ")
        .map(|(_, list)| list)
        .unwrap_or_else(|| {
            panic!(
                "unexpected unknown-role-field error: {:?}",
                unknown_aliased_role.message
            )
        });
    let role_fields: Vec<&str> = role_list.split(", ").collect();
    assert!(role_fields.contains(&"`profile`"));
    assert!(!role_fields.contains(&"`agent`") && !role_fields.contains(&"`meka`"));
}

#[test]
fn probe_name_in_bytes_preserves_utf8_replacement_char_and_filters_lossy_name() {
    let utf8_replacement = "---\nname: \"bad\u{FFFD}\"\n---\nbody\n";
    assert_eq!(
        probe_name_in_bytes(utf8_replacement.as_bytes()).as_deref(),
        Some("bad\u{FFFD}")
    );

    let mut non_utf8_body = b"---\nname: binworker\n---\n".to_vec();
    non_utf8_body.extend_from_slice(&[0xff, 0xfe]);
    assert_eq!(
        probe_name_in_bytes(&non_utf8_body).as_deref(),
        Some("binworker")
    );

    let mut replacement_with_non_utf8_body =
        "---\nname: \"bad\u{FFFD}\"\n---\n".as_bytes().to_vec();
    replacement_with_non_utf8_body.extend_from_slice(&[0xff, 0xfe]);
    assert_eq!(
        probe_name_in_bytes(&replacement_with_non_utf8_body).as_deref(),
        Some("bad\u{FFFD}")
    );

    let mut non_utf8_name = b"---\nname: bad".to_vec();
    non_utf8_name.extend_from_slice(&[0xff]);
    non_utf8_name.extend_from_slice(b"\n---\nbody\n");
    assert_eq!(probe_name_in_bytes(&non_utf8_name), None);

    let mut non_utf8_desc = b"---\nname: ok\ndescription: ".to_vec();
    non_utf8_desc.extend_from_slice(&[0xff]);
    non_utf8_desc.extend_from_slice(b"\n---\nbody\n");
    assert_eq!(probe_name_in_bytes(&non_utf8_desc).as_deref(), Some("ok"));

    let mut corrupted_fence = b"---\nname: broken\n---".to_vec();
    corrupted_fence.extend_from_slice(&[0xff, b'\n']);
    assert_eq!(probe_name_in_bytes(&corrupted_fence), None);
}
