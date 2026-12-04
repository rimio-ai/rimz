use serde_json::{Value, json};

use super::Schema;

const JSON_SCHEMA_MSG: &str = "JSON Schema is no longer accepted; write a type string such as \
                               `{ verdict: 'pass' | 'fail' }`";
const JSON_OBJECT_TEXT_MSG: &str = "JSON Schema is no longer accepted; write a type string \
                                    such as `{ verdict: 'pass' | 'fail' }` (text that parses \
                                    as a JSON object reads as JSON Schema; use unquoted keys \
                                    such as `{ kind: 'ping' }` for an object type of literals)";

#[test]
fn parses_every_grammar_construct_and_preserves_source_text() {
    let sweep = "string | {\n\
        config?: string,\n\
        deliver?: 'branch' | 'pr' | 'land' | 'none',\n\
        runner?: string | { agent?: string, team?: string },\n\
        runners?: object,\n\
        concurrency?: integer,\n\
        units?: string | (string | { id: string, after?: string[] })[],\n\
      }";
    let cases = [
        ("string", "string"),
        ("number", "number"),
        ("integer", "integer"),
        ("boolean", "boolean"),
        ("null", "null"),
        ("open object", "object"),
        ("closed empty object", "{}"),
        ("empty object with comment", "{\n  // no keys\n}"),
        ("any", "any"),
        ("single quoted literal", "'pass'"),
        ("double quoted literal", "\"pass\""),
        ("empty single quoted", "''"),
        ("empty double quoted", "\"\""),
        ("escaped single quote", r"'it\'s'"),
        ("escaped double quote", r#""say \"hi\"""#),
        ("string escapes", r#"'a\\b\'c\"d'"#),
        ("zero", "0"),
        ("neg zero", "-0"),
        ("int literal", "42"),
        ("neg int literal", "-7"),
        ("float literal", "1.5"),
        ("neg float literal", "-0.25"),
        ("exp literal", "1e3"),
        ("neg exp literal", "2.5e-2"),
        ("pos exp literal", "1e+2"),
        ("true literal", "true"),
        ("false literal", "false"),
        ("simple array", "string[]"),
        ("nested array", "number[][]"),
        ("paren union array", "(string | number)[]"),
        ("paren literal array", "('a' | 'b')[]"),
        ("paren single array", "(string)[]"),
        ("object array", "{ id: string }[]"),
        (
            "comma separated fields",
            "{ a: string, b?: number, c: boolean }",
        ),
        ("semicolon separated fields", "{ a: string; b?: number }"),
        (
            "newline separated fields",
            "{\n  a: string\n  b?: number\n}",
        ),
        ("trailing comma", "{ a: string, }"),
        ("trailing semicolon", "{ a: string; }"),
        (
            "mixed separators",
            "{\n  a: string,\n  b: number;\n  c: boolean\n}",
        ),
        (
            "quoted keys",
            "{ 'foo-bar': string, \"a.b\"?: integer, '': boolean }",
        ),
        (
            "keyword keys",
            "{ type: 'a' | 'b', string: number, null: boolean, object: any, any: null, true: false }",
        ),
        (
            "line comments as field separators and trailing EOF comment",
            "// lead comment\n{\n  a: string // hint a\n  b: number // hint b\n} // tail",
        ),
        (
            "multiline union inside newline separated object",
            "{\n  kind:\n    'a'\n    | 'b'\n  next: string\n}",
        ),
        (
            "handoff runs example",
            "{ runs: { id: number, kind: 'test' | 'build' | 'infra', tests: string[], reason: string }[] }",
        ),
        (
            "handoff status example",
            "{ status: 'done' | 'skipped' | 'blocked', summary?: string, reason?: string }",
        ),
        ("handoff sweep example", sweep),
    ];

    let got: Vec<_> = cases
        .iter()
        .map(|(label, raw)| {
            (
                *label,
                Schema::parse(raw).map(|schema| schema.as_str().to_owned()),
            )
        })
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(label, raw)| (*label, Ok((*raw).to_owned())))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn refuses_invalid_syntax_with_positions() {
    let deep_parens = format!("{}string{}", "(".repeat(65), ")".repeat(65));
    let deep_objects = format!("{}string{}", "{ a: ".repeat(65), " }".repeat(65));
    let deep_arrays = format!("string{}", "[]".repeat(65));
    let deep_grouped_arrays = format!("(string[]){}", "[]".repeat(64));
    let deep_paren_suffixes = format!("{}string{}", "(".repeat(33), ")[]".repeat(33));

    let cases: Vec<(&str, &str, &str)> = vec![
        ("empty", "", "line 1, column 1: expected a type"),
        ("spaces only", "   ", "line 1, column 4: expected a type"),
        (
            "comment only",
            "// comment\n",
            "line 2, column 1: expected a type",
        ),
        (
            "unknown type",
            "strng",
            "line 1, column 1: unknown type `strng`",
        ),
        (
            "undefined type",
            "undefined",
            "line 1, column 1: unknown type `undefined`",
        ),
        (
            "unknown keyword",
            "unknown",
            "line 1, column 1: unknown type `unknown`",
        ),
        (
            "unclosed single quote",
            "'abc",
            "line 1, column 1: unclosed string literal",
        ),
        (
            "unclosed double quote",
            "\"abc",
            "line 1, column 1: unclosed string literal",
        ),
        (
            "newline inside string",
            "'line1\nline2'",
            "line 1, column 1: unclosed string literal",
        ),
        (
            "newline escape",
            r"'\n'",
            r"line 1, column 2: invalid escape `\n` in string literal",
        ),
        (
            "tab escape",
            r"'\t'",
            r"line 1, column 2: invalid escape `\t` in string literal",
        ),
        (
            "cr escape",
            r"'\r'",
            r"line 1, column 2: invalid escape `\r` in string literal",
        ),
        (
            "backspace escape",
            r"'\b'",
            r"line 1, column 2: invalid escape `\b` in string literal",
        ),
        (
            "formfeed escape",
            r"'\f'",
            r"line 1, column 2: invalid escape `\f` in string literal",
        ),
        (
            "vtab escape",
            r"'\v'",
            r"line 1, column 2: invalid escape `\v` in string literal",
        ),
        (
            "nul escape",
            r"'\0'",
            r"line 1, column 2: invalid escape `\0` in string literal",
        ),
        (
            "slash escape",
            r"'\/'",
            r"line 1, column 2: invalid escape `\/` in string literal",
        ),
        (
            "hex escape",
            r"'\x41'",
            r"line 1, column 2: invalid escape `\x` in string literal",
        ),
        (
            "unicode escape",
            r"'\u0042'",
            r"line 1, column 2: invalid escape `\u` in string literal",
        ),
        (
            "braced unicode escape",
            r"'\u{1F600}'",
            r"line 1, column 2: invalid escape `\u` in string literal",
        ),
        (
            "backtick literal",
            "`foo`",
            "line 1, column 1: unexpected `` ` ``; expected a type",
        ),
        (
            "bare minus",
            "-",
            "line 1, column 1: invalid number literal `-`",
        ),
        (
            "trailing dot",
            "1.",
            "line 1, column 1: invalid number literal `1.`",
        ),
        (
            "dangling exponent",
            "1e",
            "line 1, column 1: invalid number literal `1e`",
        ),
        (
            "leading zero",
            "01",
            "line 1, column 1: invalid number literal `01`",
        ),
        (
            "overflow number",
            "1e9999",
            "line 1, column 1: invalid number literal `1e9999`",
        ),
        ("empty parens", "()", "line 1, column 2: expected a type"),
        (
            "unclosed parens",
            "(string | number",
            "line 1, column 17: expected `)`",
        ),
        (
            "trailing pipe",
            "'a' |",
            "line 1, column 6: expected a type",
        ),
        ("leading pipe", "| 'a'", "line 1, column 1: expected a type"),
        (
            "double pipe",
            "'a' | | 'b'",
            "line 1, column 7: expected a type",
        ),
        (
            "unclosed bracket",
            "string[",
            "line 1, column 8: expected `]` after `[`",
        ),
        (
            "indexed bracket",
            "string[0]",
            "line 1, column 8: expected `]` after `[`",
        ),
        (
            "missing colon",
            "{ a string }",
            "line 1, column 5: expected `:` after field `a`",
        ),
        (
            "missing field separator",
            "{ a: string b: number }",
            "line 1, column 13: expected `,`, `;`, newline, or `}` after field `a`",
        ),
        (
            "leading comma",
            "{ , }",
            "line 1, column 3: expected a field name or `}`",
        ),
        (
            "double comma",
            "{ a: string,, b: number }",
            "line 1, column 13: expected a field name or `}`",
        ),
        (
            "unclosed object",
            "{ a: string",
            "line 1, column 12: expected `,`, `;`, newline, or `}` after field `a`",
        ),
        (
            "brace inside line comment",
            "{ a: string // }\n",
            "line 2, column 1: expected a field name or `}`",
        ),
        (
            "duplicate field",
            "{ a: string, a: number }",
            "line 1, column 14: duplicate field `a`",
        ),
        (
            "duplicate quoted field",
            "{ a: string, 'a': number }",
            "line 1, column 14: duplicate field `a`",
        ),
        (
            "trailing token",
            "string number",
            "line 1, column 8: unexpected `number`",
        ),
        (
            "multiline utf8 column",
            "{\n  a: 'é' | bogus\n}",
            "line 2, column 12: unknown type `bogus`",
        ),
        (
            "deep parens",
            &deep_parens,
            "line 1, column 65: type nests deeper than 64 levels",
        ),
        (
            "deep objects",
            &deep_objects,
            "line 1, column 321: type nests deeper than 64 levels",
        ),
        (
            "deep arrays",
            &deep_arrays,
            "line 1, column 135: type nests deeper than 64 levels",
        ),
        (
            "deep grouped arrays",
            &deep_grouped_arrays,
            "line 1, column 135: type nests deeper than 64 levels",
        ),
        (
            "deep paren suffixes",
            &deep_paren_suffixes,
            "line 1, column 134: type nests deeper than 64 levels",
        ),
    ];

    let got: Vec<_> = cases
        .iter()
        .map(|(label, raw, _)| (*label, Schema::parse(raw).err()))
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(label, _, expected)| (*label, Some((*expected).to_owned())))
        .collect();
    assert_eq!(got, want);

    assert!(
        Schema::parse(&format!("(string[]){}", "[]".repeat(62))).is_ok(),
        "64 combined nesting levels across parens and array suffixes must parse"
    );
    assert!(
        Schema::parse(&format!("{}string{}", "(".repeat(32), ")[]".repeat(32))).is_ok(),
        "32 nested parens each with an array suffix (64 levels) must parse"
    );
}

#[test]
fn union_rules_accept_mixed_kinds_and_refuse_multiple_objects_or_arrays() {
    let accepted = [
        "'a' | null",
        "'a' | string",
        "integer | number",
        "any | { a: string }",
        "any | string[]",
        "'auto' | { host: string }",
        "string | { a: string } | number[] | null",
        "(string | { id: string })[]",
    ];
    let got_ok: Vec<_> = accepted
        .iter()
        .map(|raw| (*raw, Schema::parse(raw).err()))
        .collect();
    let want_ok: Vec<_> = accepted.iter().map(|raw| (*raw, None)).collect();
    assert_eq!(got_ok, want_ok);

    let refused = [
        (
            "two shapes",
            "{ a: string } | { b: number }",
            "line 1, column 17: a union cannot contain more than one object type",
        ),
        (
            "object and shape",
            "object | { a: string }",
            "line 1, column 10: a union cannot contain more than one object type",
        ),
        (
            "empty and shape",
            "{} | { a: string }",
            "line 1, column 6: a union cannot contain more than one object type",
        ),
        (
            "object and empty",
            "object | {}",
            "line 1, column 10: a union cannot contain more than one object type",
        ),
        (
            "two open objects",
            "object | object",
            "line 1, column 10: a union cannot contain more than one object type",
        ),
        (
            "two empty objects",
            "{} | {}",
            "line 1, column 6: a union cannot contain more than one object type",
        ),
        (
            "flattened nested objects",
            "({ a: string } | string) | { b: number }",
            "line 1, column 28: a union cannot contain more than one object type",
        ),
        (
            "nested field objects",
            "{ nested: { a: string } | { b: number } }",
            "line 1, column 27: a union cannot contain more than one object type",
        ),
        (
            "two arrays",
            "string[] | number[]",
            "line 1, column 12: a union cannot contain more than one array type",
        ),
        (
            "same arrays",
            "string[] | string[]",
            "line 1, column 12: a union cannot contain more than one array type",
        ),
        (
            "flattened nested arrays",
            "(string[] | null) | boolean[]",
            "line 1, column 21: a union cannot contain more than one array type",
        ),
        (
            "two object arrays",
            "({ a: string })[] | ({ b: number })[]",
            "line 1, column 21: a union cannot contain more than one array type",
        ),
    ];
    let got_err: Vec<_> = refused
        .iter()
        .map(|(label, raw, _)| (*label, Schema::parse(raw).err()))
        .collect();
    let want_err: Vec<_> = refused
        .iter()
        .map(|(label, _, expected)| (*label, Some((*expected).to_owned())))
        .collect();
    assert_eq!(got_err, want_err);
}

#[test]
fn refuses_retired_json_schema_text_and_non_string_serde_values() {
    let retired = [
        r#"{"type":"string"}"#,
        r#"  {"type": "object", "required": ["verdict"], "properties": {"verdict": {"type": "string"}}}  "#,
        r#"{"enum":["a","b"]}"#,
        r#"{"items":{"type":"string"}}"#,
        r#"{"required":["a"]}"#,
        r#"{"properties":{"a":{"type":"string"}}}"#,
        r#"{"type":"object","additionalProperties":false}"#,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"string","description":"verdict"}"#,
        r#"{"type":"string","minLength":1}"#,
        r#"{"type":"object","required":["a"]}"#,
        r#"{"answer":{"type":"string"}}"#,
        r#"{"type": "ok", "extra": "v"}"#,
    ];
    let got_retired: Vec<_> = retired
        .iter()
        .map(|raw| (*raw, Schema::parse(raw).err()))
        .collect();
    let want_retired: Vec<_> = retired
        .iter()
        .map(|raw| (*raw, Some(JSON_OBJECT_TEXT_MSG.to_owned())))
        .collect();
    assert_eq!(got_retired, want_retired);

    let allowed = [
        "{}",
        "{ kind: 'ping' }",
        "{ type: 'string' }",
        r#"{"type": string}"#,
    ];
    let got_allowed: Vec<_> = allowed
        .iter()
        .map(|raw| (*raw, Schema::parse(raw).err()))
        .collect();
    let want_allowed: Vec<_> = allowed.iter().map(|raw| (*raw, None)).collect();
    assert_eq!(got_allowed, want_allowed);

    let raw = "{\n  // verdict hint\n  verdict: 'pass' | 'fail'\n}";
    let parsed = Schema::parse(raw).expect("valid multiline schema");
    let serialized = serde_json::to_value(&parsed).expect("serialize as string");
    assert_eq!(serialized, Value::String(raw.to_owned()));
    let round_tripped: Schema = serde_json::from_value(serialized).expect("deserialize");
    assert_eq!(round_tripped, parsed);

    let serde_cases = [
        ("object literal", json!({"type": "object"}), JSON_SCHEMA_MSG),
        ("empty object literal", json!({}), JSON_SCHEMA_MSG),
        (
            "null",
            json!(null),
            "invalid type: null, expected a type string such as `{ verdict: 'pass' | 'fail' }`",
        ),
        (
            "integer",
            json!(42),
            "invalid type: integer `42`, expected a type string such as `{ verdict: 'pass' | 'fail' }`",
        ),
        (
            "boolean",
            json!(true),
            "invalid type: boolean `true`, expected a type string such as `{ verdict: 'pass' | 'fail' }`",
        ),
        (
            "array",
            json!(["string"]),
            "invalid type: sequence, expected a type string such as `{ verdict: 'pass' | 'fail' }`",
        ),
    ];
    let got_serde: Vec<_> = serde_cases
        .iter()
        .map(|(label, value, _)| {
            (
                *label,
                serde_json::from_value::<Schema>(value.clone())
                    .err()
                    .map(|e| e.to_string()),
            )
        })
        .collect();
    let want_serde: Vec<_> = serde_cases
        .iter()
        .map(|(label, _, expected)| (*label, Some((*expected).to_owned())))
        .collect();
    assert_eq!(got_serde, want_serde);
}

#[test]
fn value_checking_covers_literals_unions_strict_lenient_and_paths() {
    let check = |raw: &str, strict: bool, value: Value| -> Result<Option<String>, String> {
        let schema = Schema::parse(raw)?;
        Ok(if strict {
            schema.args_misfit(&value)
        } else {
            schema.answer_misfit(&value)
        })
    };

    let sweep = "string | {\n\
        config?: string,\n\
        deliver?: 'branch' | 'pr' | 'land' | 'none',\n\
        runner?: string | { agent?: string, team?: string },\n\
        runners?: object,\n\
        concurrency?: integer,\n\
        units?: string | (string | { id: string, after?: string[] })[],\n\
      }";

    let cases: Vec<(&str, &str, bool, Value, Option<&str>)> = vec![
        ("int accepts i64", "integer", false, json!(-2), None),
        ("int accepts 1.0", "integer", false, json!(1.0), None),
        (
            "int rejects 1.5",
            "integer",
            false,
            json!(1.5),
            Some("`answer` is not `integer`"),
        ),
        ("number literal 1 matches 1.0", "1", false, json!(1.0), None),
        (
            "number literal 0 matches -0.0",
            "0",
            false,
            json!(-0.0),
            None,
        ),
        (
            "number literal -3 matches -3.0",
            "-3",
            false,
            json!(-3.0),
            None,
        ),
        ("exp literal matches int", "1e3", false, json!(1000), None),
        (
            "number literal rejects other number",
            "1",
            false,
            json!(2),
            Some("`answer` is not `1`"),
        ),
        (
            "escaped string literal matches",
            r#"'it\'s \\ \"ok\"'"#,
            false,
            json!("it's \\ \"ok\""),
            None,
        ),
        (
            "escaped string literal mismatch describes quotes and backslashes",
            r#"'it\'s \\ \"ok\"'"#,
            false,
            json!("no"),
            Some(r#"`answer` is not `'it\'s \\ "ok"'`"#),
        ),
        ("bool literal true fits", "true", false, json!(true), None),
        (
            "bool literal true rejects false",
            "true",
            false,
            json!(false),
            Some("`answer` is not `true`"),
        ),
        (
            "string literal double quotes",
            "\"ok\"",
            false,
            json!("ok"),
            None,
        ),
        (
            "optional accepts absence",
            "{ a?: string }",
            false,
            json!({}),
            None,
        ),
        (
            "optional rejects null",
            "{ a?: string }",
            false,
            json!({ "a": null }),
            Some("`answer.a` is not `string`"),
        ),
        (
            "optional nullable accepts null",
            "{ a?: string | null }",
            false,
            json!({ "a": null }),
            None,
        ),
        (
            "strict open object accepts arbitrary keys",
            "object",
            true,
            json!({ "x": 1, "y": "z" }),
            None,
        ),
        (
            "strict empty object rejects key",
            "{}",
            true,
            json!({ "x": 1 }),
            Some("`args` has unknown key `x`; expected no keys"),
        ),
        (
            "lenient empty object ignores key",
            "{}",
            false,
            json!({ "x": 1 }),
            None,
        ),
        (
            "strict single field typo",
            "{ base: string }",
            true,
            json!({ "baze": "main" }),
            Some("`args` has unknown key `baze`; expected only `base`"),
        ),
        (
            "strict multiple fields sorted",
            "{ b: string, a?: integer }",
            true,
            json!({ "z": 1 }),
            Some("`args` has unknown key `z`; expected one of `a`, `b`"),
        ),
        (
            "lenient ignores unknown keys",
            "{ b: string }",
            false,
            json!({ "b": "ok", "extra": 1 }),
            None,
        ),
        (
            "union descends into sole object on wrong field",
            "string | { id: string }",
            false,
            json!({ "id": 1 }),
            Some("`answer.id` is not `string`"),
        ),
        (
            "union descends into sole object on missing field",
            "string | { id: string }",
            false,
            json!({}),
            Some("`answer` lacks the required `id`"),
        ),
        (
            "strict union descends into sole object on unknown key",
            "string | { id: string }",
            true,
            json!({ "id": "a", "extra": 1 }),
            Some("`args` has unknown key `extra`; expected only `id`"),
        ),
        (
            "union descends into sole array and inner object",
            "string | (string | { id: string })[]",
            false,
            json!(["ok", { "id": 9 }]),
            Some("`answer[1].id` is not `string`"),
        ),
        (
            "union mismatch reports type summary",
            "string | { id: string }",
            false,
            json!(42),
            Some("`answer` is not `string | object`"),
        ),
        (
            "literal union mismatch lists literals",
            "{ verdict: 'pass' | 'fail' }",
            false,
            json!({ "verdict": "maybe" }),
            Some("`answer.verdict` is not `'pass' | 'fail'`"),
        ),
        (
            "nullable int mismatch",
            "{ score?: integer | null }",
            false,
            json!({ "score": 1.5 }),
            Some("`answer.score` is not `integer | null`"),
        ),
        (
            "any in union accepts anything",
            "any | { id: string }",
            false,
            json!({ "id": 9 }),
            None,
        ),
        (
            "any after object in union still accepts anything",
            "{ id: string } | any",
            false,
            json!({ "id": 9 }),
            None,
        ),
        (
            "literal beside base type accepts other string",
            "'a' | string",
            false,
            json!("b"),
            None,
        ),
        (
            "integer beside number accepts float",
            "integer | number",
            false,
            json!(1.5),
            None,
        ),
        ("sweep accepts string", sweep, true, json!("quick"), None),
        (
            "sweep accepts full object",
            sweep,
            true,
            json!({
                "deliver": "pr",
                "runner": { "team": "core" },
                "runners": { "custom": [1, 2] },
                "concurrency": 4,
                "units": ["u1", { "id": "u2", "after": ["u1"] }],
            }),
            None,
        ),
        (
            "sweep pinpoints bad nested unit field",
            sweep,
            true,
            json!({ "units": ["u1", { "id": "u2", "after": [123] }] }),
            Some("`args.units[1].after[0]` is not `string`"),
        ),
    ];

    let got: Vec<_> = cases
        .iter()
        .map(|(label, raw, strict, value, _)| (*label, check(raw, *strict, value.clone())))
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(label, _, _, _, expected)| (*label, Ok(expected.map(str::to_owned))))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn placeholder_follows_d7_rules_and_fits_its_schema() {
    let cases = [
        ("string", json!("")),
        ("number", json!(0)),
        ("integer", json!(0)),
        ("boolean", json!(false)),
        ("null", json!(null)),
        ("object", json!({})),
        ("any", json!({})),
        ("{}", json!({})),
        ("string[]", json!([])),
        ("{ a: string }[]", json!([])),
        ("'done' | 'blocked'", json!("done")),
        ("1 | 2", json!(1)),
        ("true | false", json!(true)),
        ("string | { a: number }", json!("")),
        ("{ a: number } | string", json!({ "a": 0 })),
        (
            "{ status: 'done' | 'skipped', count: integer, reason?: string }",
            json!({ "status": "done", "count": 0 }),
        ),
    ];

    let got: Vec<_> = cases
        .iter()
        .map(|(raw, _)| {
            let result = Schema::parse(raw).map(|schema| {
                let value = schema.placeholder();
                let answer = schema.answer_misfit(&value);
                let args = schema.args_misfit(&value);
                (value, answer, args)
            });
            (*raw, result)
        })
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(raw, expected)| (*raw, Ok((expected.clone(), None, None))))
        .collect();
    assert_eq!(got, want);
}
