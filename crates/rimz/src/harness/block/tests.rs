use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::*;

/// The refusal's head: the text before its first `: `, which names the field a grammar refused.
fn head(refusal: Option<String>) -> Option<String> {
    refusal.map(|refusal| match refusal.split_once(": ") {
        Some((head, _)) => head.to_owned(),
        None => refusal,
    })
}

fn refusal<B: Block>(object: Value, caller: Caller) -> Option<String> {
    head(parse::<B>(object, caller).err())
}

fn by_name(name: BlockName, object: Value, caller: Caller) -> Option<String> {
    match name {
        BlockName::Agent => refusal::<Agent>(object, caller),
        BlockName::Team => refusal::<Team>(object, caller),
        BlockName::Shell => refusal::<Shell>(object, caller),
        BlockName::Watch => refusal::<Watch>(object, caller),
        BlockName::Workflow => refusal::<Workflow>(object, caller),
        BlockName::Schedule => match caller {
            Caller::Script => refusal::<Schedule>(object, caller),
            Caller::Tool => head(
                parse::<Schedule>(object, caller)
                    .and_then(|schedule| match schedule.tool {
                        ScheduleTool::Agent => schedule.booked::<Agent>().map(|_| ()),
                        ScheduleTool::Team => schedule.booked::<Team>().map(|_| ()),
                        ScheduleTool::Shell => schedule.booked::<Shell>().map(|_| ()),
                        ScheduleTool::Workflow => Ok(()),
                    })
                    .err(),
            ),
        },
        BlockName::Now => refusal::<Now>(object, caller),
        BlockName::Sleep => refusal::<Sleep>(object, caller),
    }
}

/// One object per block that parses for either caller, with the fields each requires.
fn minimal() -> Vec<(BlockName, Value, &'static [&'static str])> {
    vec![
        (
            BlockName::Agent,
            json!({ "profile": "judge", "prompt": "Review." }),
            &["profile", "prompt"],
        ),
        (
            BlockName::Team,
            json!({ "team": "feature", "prompt": "Build.", "worktree": "fix-tokens" }),
            &["team", "prompt"],
        ),
        (
            BlockName::Shell,
            json!({ "command": "cargo xtask check" }),
            &["command"],
        ),
        (BlockName::Watch, json!({ "when": "pr=merged" }), &["when"]),
        (BlockName::Workflow, json!({ "name": "land" }), &[]),
        (
            BlockName::Schedule,
            json!({ "name": "triage", "trigger": "cron", "value": "0 9 * * mon-fri",
                    "tool": "agent", "arguments": { "profile": "triager", "prompt": "Rule." } }),
            &["name", "trigger", "value", "tool", "arguments"],
        ),
        (BlockName::Now, json!({}), &[]),
        (BlockName::Sleep, json!({ "for": "15m" }), &["for"]),
    ]
}

fn with(mut object: Value, field: &str, value: Value) -> Value {
    object
        .as_object_mut()
        .expect("every fixture object is a JSON object")
        .insert(field.to_owned(), value);
    object
}

#[test]
fn each_block_parses_its_minimal_object_for_both_callers() {
    let mut refused = Vec::new();
    for (name, object, _) in minimal() {
        for caller in [Caller::Tool, Caller::Script] {
            refused.push((name, caller, by_name(name, object.clone(), caller)));
        }
    }
    refused.retain(|(_, _, refusal)| refusal.is_some());
    assert_eq!(refused, Vec::new());
}

#[test]
fn every_required_field_is_refused_when_missing() {
    let mut got = Vec::new();
    let mut want = Vec::new();
    for (name, object, required) in minimal() {
        for field in required {
            let mut object = object.clone();
            object
                .as_object_mut()
                .expect("every fixture object is a JSON object")
                .remove(*field);
            got.push((name, by_name(name, object, Caller::Tool)));
            want.push((name, Some(format!("missing field `{field}`"))));
        }
    }
    assert_eq!(got, want);
}

#[test]
fn an_unknown_field_is_refused_on_every_block() {
    let got: Vec<_> = minimal()
        .into_iter()
        .map(|(name, object, _)| {
            let refusal = by_name(name, with(object, "bogus", json!(1)), Caller::Tool);
            (
                name,
                refusal.map(|refusal| refusal.split(',').next().map(str::to_owned)),
            )
        })
        .collect();
    let want: Vec<_> = minimal()
        .into_iter()
        .map(|(name, ..)| (name, Some(Some("unknown field `bogus`".to_owned()))))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn a_script_cannot_pass_the_fields_that_wake_a_calling_agent_or_own_its_run() {
    let cases = [
        (
            BlockName::Shell,
            json!({ "command": "make", "on": "fail" }),
            "on",
        ),
        (
            BlockName::Shell,
            json!({ "command": "make", "check_in": "10m" }),
            "check_in",
        ),
        (
            BlockName::Watch,
            json!({ "when": "pr=merged", "check_in": "10m" }),
            "check_in",
        ),
        (
            BlockName::Workflow,
            json!({ "name": "land", "detach": true }),
            "detach",
        ),
        (
            BlockName::Workflow,
            json!({ "name": "land", "worktree": "pr-1" }),
            "worktree",
        ),
        (
            BlockName::Workflow,
            json!({ "name": "land", "max_launches": 4 }),
            "max_launches",
        ),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(name, object, _)| {
            (
                by_name(*name, object.clone(), Caller::Script),
                by_name(*name, object.clone(), Caller::Tool),
            )
        })
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(name, _, field)| {
            (
                Some(format!(
                    "a script awaits its calls and owns its run, so its `{}` does not take `{field}`",
                    name.as_str()
                )),
                None,
            )
        })
        .collect();
    assert_eq!(got, want);
}

#[test]
fn workflow_rejects_run_for_both_callers_and_typescript_omits_it() {
    let expected = "unknown field `run`, expected one of `name`, `path`, `script`, `args`, \
                    `worktree`, `cwd`, `timeout`, `max_launches`, `give_up`, `skip_capacity`, \
                    `detach`";
    let object = json!({ "run": "wf-123" });
    let actual: Vec<_> = [Caller::Script, Caller::Tool]
        .into_iter()
        .map(|caller| (caller, parse::<Workflow>(object.clone(), caller).err()))
        .collect();
    assert_eq!(
        actual,
        vec![
            (Caller::Script, Some(expected.to_owned())),
            (Caller::Tool, Some(expected.to_owned())),
        ]
    );
    let ts = typescript();
    assert!(!ts.contains("ended `run`"), "stale run JSDoc in:\n{ts}");
    assert!(!ts.contains("or run id"), "stale run id JSDoc in:\n{ts}");
}

#[test]
fn every_duration_field_is_parsed() {
    let bad = json!("soon");
    let cases: Vec<(BlockName, Value, &str)> = vec![
        (
            BlockName::Agent,
            with(
                json!({ "profile": "p", "prompt": "x" }),
                "timeout",
                bad.clone(),
            ),
            "`timeout`",
        ),
        (
            BlockName::Team,
            with(
                json!({ "team": "t", "prompt": "x", "worktree": "w" }),
                "timeout",
                bad.clone(),
            ),
            "`timeout`",
        ),
        (
            BlockName::Shell,
            with(json!({ "command": "make" }), "timeout", bad.clone()),
            "`timeout`",
        ),
        (
            BlockName::Shell,
            with(json!({ "command": "make" }), "check_in", bad.clone()),
            "`check_in`",
        ),
        (
            BlockName::Watch,
            json!({ "when": "pr=merged", "timeout": "soon" }),
            "`timeout`",
        ),
        (
            BlockName::Watch,
            json!({ "when": "pr=merged", "check_in": "soon" }),
            "`check_in`",
        ),
        (
            BlockName::Watch,
            json!({ "when": "pr=merged", "check_in": "24h" }),
            "`check_in`",
        ),
        (
            BlockName::Workflow,
            json!({ "name": "land", "timeout": "soon" }),
            "`timeout`",
        ),
        (
            BlockName::Schedule,
            json!({ "name": "n", "trigger": "at", "value": "soon", "tool": "agent",
                    "arguments": { "profile": "p", "prompt": "x" } }),
            "`value`",
        ),
        (
            BlockName::Schedule,
            json!({ "name": "n", "trigger": "at", "value": "0m", "tool": "agent",
                    "arguments": { "profile": "p", "prompt": "x" } }),
            "`value`",
        ),
        (
            BlockName::Schedule,
            json!({ "name": "n", "trigger": "when", "value": "pr=merged", "for": "soon",
                    "tool": "agent", "arguments": { "profile": "p", "prompt": "x" } }),
            "`for`",
        ),
        (BlockName::Sleep, json!({ "for": "soon" }), "`for`"),
        (BlockName::Sleep, json!({ "for": "366d" }), "`for`"),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(name, object, _)| by_name(*name, object.clone(), Caller::Tool))
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(_, _, field)| Some((*field).to_owned()))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn conditions_and_clocks_are_parsed() {
    let arguments = json!({ "profile": "p", "prompt": "x" });
    let cases: Vec<(BlockName, Value, Option<&str>)> = vec![
        (BlockName::Watch, json!({ "when": "pr=merged" }), None),
        (BlockName::Watch, json!({ "when": "pr=" }), Some("`when`")),
        (BlockName::Watch, json!({ "when": "&&" }), Some("`when`")),
        (
            BlockName::Schedule,
            json!({ "name": "n", "trigger": "when", "value": "pr=", "tool": "agent", "arguments": arguments }),
            Some("`value`"),
        ),
        (
            BlockName::Schedule,
            json!({ "name": "n", "trigger": "at", "value": "teatime", "tool": "agent", "arguments": arguments }),
            Some("`value`"),
        ),
        (
            BlockName::Schedule,
            json!({ "name": "n", "trigger": "at", "value": "09:30", "tool": "agent", "arguments": arguments }),
            None,
        ),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(name, object, _)| by_name(*name, object.clone(), Caller::Tool))
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(_, _, refusal)| refusal.map(str::to_owned))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn a_watch_takes_the_watch_tool_fields_and_a_timeout() {
    let cases = [
        json!({ "when": "pr=merged || pr=closed", "label": "land it", "cwd": "/src",
                "timeout": "3d" }),
        json!({ "when": "pr=merged", "cases": [{ "when": "pr=merged", "outcome": "m" }] }),
        json!({ "when": "pr=merged", "for": "5m" }),
        json!({ "trigger": "in", "value": "15m" }),
        json!({ "label": "land it" }),
    ];
    let got: Vec<_> = cases
        .into_iter()
        .map(|object| refusal::<Watch>(object, Caller::Tool))
        .map(|refusal| refusal.map(|refusal| refusal.split(',').next().map(str::to_owned)))
        .collect();
    let want: Vec<Option<Option<String>>> = [
        None,
        Some("unknown field `cases`"),
        Some("unknown field `for`"),
        Some("unknown field `trigger`"),
        Some("missing field `when`"),
    ]
    .into_iter()
    .map(|refusal| refusal.map(|refusal| Some(refusal.to_owned())))
    .collect();
    assert_eq!(got, want);
}

#[test]
fn an_answer_schema_takes_a_type_string_and_refuses_json_schema_and_bad_unions() {
    let schema = |schema: Value| json!({ "profile": "judge", "prompt": "x", "schema": schema });
    let json_schema_msg = "`schema`: JSON Schema is no longer accepted; write a type string such as \
                           `{ verdict: 'pass' | 'fail' }`";
    let json_object_text_msg = "`schema`: JSON Schema is no longer accepted; write a type string \
                                such as `{ verdict: 'pass' | 'fail' }` (text that parses as a \
                                JSON object reads as JSON Schema; use unquoted keys such as \
                                `{ kind: 'ping' }` for an object type of literals)";
    let cases = [
        (
            "valid type string",
            schema(json!(
                "{ outcome: 'done' | 'blocked', question?: string, list?: string[] }"
            )),
            None,
        ),
        ("nullable primitive", schema(json!("string | null")), None),
        ("null clears schema", schema(json!(null)), None),
        (
            "json schema object",
            schema(json!({ "type": "object", "required": ["outcome"] })),
            Some(json_schema_msg),
        ),
        (
            "empty object value",
            schema(json!({})),
            Some(json_schema_msg),
        ),
        (
            "json object schema string",
            schema(json!(r#"{"type":"string"}"#)),
            Some(json_object_text_msg),
        ),
        (
            "non-string boolean",
            schema(json!(true)),
            Some(
                "`schema`: invalid type: boolean `true`, expected a type string such as `{ verdict: 'pass' | 'fail' }`",
            ),
        ),
        (
            "unknown type keyword",
            schema(json!("strng")),
            Some("`schema`: line 1, column 1: unknown type `strng`"),
        ),
        (
            "two objects in union",
            schema(json!("{ a: string } | { b: number }")),
            Some("`schema`: line 1, column 17: a union cannot contain more than one object type"),
        ),
        (
            "two arrays in union",
            schema(json!("string[] | number[]")),
            Some("`schema`: line 1, column 12: a union cannot contain more than one array type"),
        ),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(label, object, _)| (*label, parse::<Agent>(object.clone(), Caller::Script).err()))
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(label, _, expected)| (*label, expected.map(str::to_owned)))
        .collect();
    assert_eq!(got, want);

    let booking = |schema: Value| {
        json!({
            "name": "n",
            "trigger": "at",
            "value": "5m",
            "tool": "agent",
            "arguments": { "profile": "judge", "prompt": "x", "schema": schema },
        })
    };
    assert_eq!(
        parse::<Schedule>(
            booking(json!("{ verdict: 'pass' | 'fail' }")),
            Caller::Script
        )
        .err(),
        None
    );
    assert_eq!(
        parse::<Schedule>(booking(json!({ "type": "object" })), Caller::Script).err(),
        Some(format!("`arguments`: {json_schema_msg}"))
    );
    assert_eq!(
        parse::<Schedule>(booking(json!("'a\0b'")), Caller::Script).err(),
        Some(
            "`arguments.schema` holds a NUL character, which a fire's launch cannot pass"
                .to_owned()
        )
    );
}

#[test]
fn an_answer_fits_its_schema_or_names_its_first_misfit() {
    let schema = Schema::parse(
        "{ verdict: 'pass' | 'fail', notes: string[], score?: integer | null, rank?: 1 | 2 }",
    )
    .expect("valid schema");
    let misfit = |answer: Value| schema.answer_misfit(&answer);
    assert_eq!(misfit(json!({ "verdict": "pass", "notes": [] })), None);
    assert_eq!(
        misfit(json!({ "verdict": "pass", "notes": ["a"], "score": null, "extra": 1 })),
        None
    );
    // A number with no fractional part is an integer, and number literals compare numerically.
    assert_eq!(
        misfit(json!({ "verdict": "pass", "notes": [], "score": 2.0, "rank": 1.0 })),
        None
    );
    for (answer, expected) in [
        (json!("pass"), "`answer` is not `object`"),
        (
            json!({ "verdict": "pass" }),
            "`answer` lacks the required `notes`",
        ),
        (
            json!({ "verdict": "maybe", "notes": [] }),
            "`answer.verdict` is not `'pass' | 'fail'`",
        ),
        (
            json!({ "verdict": "fail", "notes": ["a", 2] }),
            "`answer.notes[1]` is not `string`",
        ),
        (
            json!({ "verdict": "fail", "notes": [], "score": 1.5 }),
            "`answer.score` is not `integer | null`",
        ),
    ] {
        assert_eq!(misfit(answer).as_deref(), Some(expected));
    }
}

#[test]
fn args_misfit_is_strict_on_listed_properties_and_keeps_open_objects_and_lenient_answers() {
    let strict_schema = Schema::parse(
        "{\n\
           base: string,\n\
           limit?: integer,\n\
           nested?: { only?: boolean },\n\
           meta?: object,\n\
           items?: { id?: string }[],\n\
         }",
    )
    .expect("valid strict schema");
    let empty_props = Schema::parse("{}").expect("valid empty shape");
    let open_schema = Schema::parse("object").expect("valid open object");

    let cases: Vec<(&str, Option<String>, Option<&str>)> = vec![
        (
            "valid args with open nested object",
            strict_schema.args_misfit(&json!({
                "base": "origin/main",
                "nested": { "only": true },
                "meta": { "anything": 1, "deep": [2] },
                "items": [{ "id": "a" }],
            })),
            None,
        ),
        (
            "unknown top-level key",
            strict_schema.args_misfit(&json!({ "base": "main", "bogus": 1 })),
            Some(
                "`args` has unknown key `bogus`; expected one of `base`, `items`, `limit`, `meta`, `nested`",
            ),
        ),
        (
            "typo of required key names unknown key first",
            strict_schema.args_misfit(&json!({ "baze": "main" })),
            Some(
                "`args` has unknown key `baze`; expected one of `base`, `items`, `limit`, `meta`, `nested`",
            ),
        ),
        (
            "missing required key",
            strict_schema.args_misfit(&json!({})),
            Some("`args` lacks the required `base`"),
        ),
        (
            "unknown nested key with single property",
            strict_schema
                .args_misfit(&json!({ "base": "main", "nested": { "only": true, "extra": 2 } })),
            Some("`args.nested` has unknown key `extra`; expected only `only`"),
        ),
        (
            "unknown key in array item object",
            strict_schema.args_misfit(
                &json!({ "base": "main", "items": [{ "id": "a" }, { "id": "b", "extra": 3 }] }),
            ),
            Some("`args.items[1]` has unknown key `extra`; expected only `id`"),
        ),
        (
            "unknown key when shape is empty",
            empty_props.args_misfit(&json!({ "extra": 1 })),
            Some("`args` has unknown key `extra`; expected no keys"),
        ),
        (
            "empty object accepted when shape is empty",
            empty_props.args_misfit(&json!({})),
            None,
        ),
        (
            "open object stays open",
            open_schema.args_misfit(&json!({ "anything": 1, "else": true })),
            None,
        ),
        (
            "agent answer stays lenient for unknown top-level and nested keys",
            strict_schema.answer_misfit(&json!({
                "base": "main",
                "extra": 1,
                "nested": { "only": true, "nested_extra": 2 },
                "items": [{ "id": "a", "item_extra": 3 }],
            })),
            None,
        ),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(label, got, _)| (*label, got.as_deref()))
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(label, _, want)| (*label, *want))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn the_tool_refusals_hold_for_both_callers() {
    let agent = json!({ "profile": "p", "prompt": "x" });
    let booking = |extra: Value| {
        let mut object = json!({ "name": "n", "trigger": "cron", "value": "0 9 * * *", "tool": "agent",
                                 "arguments": { "profile": "p", "prompt": "x" } });
        for (field, value) in extra.as_object().expect("an object of extra fields") {
            object = with(object, field, value.clone());
        }
        object
    };
    let cases: Vec<(BlockName, Value, &str)> = vec![
        (
            BlockName::Agent,
            json!({ "profile": " ", "prompt": "x" }),
            "`profile` is blank",
        ),
        (
            BlockName::Agent,
            with(
                with(agent.clone(), "worktree", json!("w")),
                "cwd",
                json!("/tmp"),
            ),
            "give at most one of `worktree` and `cwd`",
        ),
        (
            BlockName::Agent,
            with(agent.clone(), "existing", json!(true)),
            "`existing` needs `worktree`",
        ),
        (
            BlockName::Agent,
            with(agent.clone(), "fresh", json!(true)),
            "unknown field `fresh`, expected one of `profile`, `prompt`, `description`, `name`, \
             `model`, `effort`, `harness`, `worktree`, `existing`, `cwd`, `stay`, `schema`, \
             `timeout`, `report`",
        ),
        (
            BlockName::Agent,
            with(agent, "from_pr", json!("1")),
            "unknown field `from_pr`, expected one of `profile`, `prompt`, `description`, `name`, \
             `model`, `effort`, `harness`, `worktree`, `existing`, `cwd`, `stay`, `schema`, \
             `timeout`, `report`",
        ),
        (
            BlockName::Team,
            json!({ "team": "t", "prompt": "x" }),
            "missing field `worktree`",
        ),
        (
            BlockName::Team,
            json!({ "team": "t", "prompt": "x", "worktree": "w", "fresh": true }),
            "unknown field `fresh`, expected one of `team`, `prompt`, `worktree`, `existing`, \
             `description`, `timeout`, `report`",
        ),
        (
            BlockName::Shell,
            json!({ "command": " " }),
            "`command` is blank",
        ),
        (
            BlockName::Shell,
            json!({ "command": "x", "input": "text" }),
            "invalid type",
        ),
        (
            BlockName::Workflow,
            json!({ "name": "a/b" }),
            "`name` is an installed workflow's name, not a path; pass `path` instead",
        ),
        (
            BlockName::Workflow,
            json!({ "script": " " }),
            "`script` is blank",
        ),
        (
            BlockName::Workflow,
            json!({ "name": "land", "give_up": "soon" }),
            "`give_up`",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "for": "5m" })),
            "`for` takes a `when` trigger",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "repeat": true })),
            "`repeat` takes a `when` trigger",
        ),
        (
            BlockName::Schedule,
            json!({ "name": "n", "trigger": "at", "value": "5m", "tool": "agent",
                                      "arguments": { "profile": "p", "prompt": "x" }, "overlap": "skip" }),
            "`overlap` takes a repeating trigger",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "worktree": "-x" })),
            "`worktree` starts with `-`, which a fire's launch reads as a flag",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "arguments": { "profile": "p", "prompt": "x", "worktree": "w" } })),
            "`arguments.worktree`",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "arguments": { "profile": "p" } })),
            "`arguments`",
        ),
        (
            BlockName::Schedule,
            json!({ "name": "n", "trigger": "cron", "value": " ", "tool": "agent",
                                      "arguments": { "profile": "p", "prompt": "x" } }),
            "`value` is blank",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "arguments": { "profile": "-w", "prompt": "x" } })),
            "`arguments.profile` starts with `-`, which a fire's launch reads as a flag",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "arguments": { "profile": "@coder", "prompt": "x" } })),
            "`arguments.profile` is a profile, not an address or scope",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "arguments": { "profile": " logs ", "prompt": "x" } })),
            "`arguments.profile` `logs` is a `rimz agents` verb, which a fire's launch reads in \
             place of a profile",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "arguments": { "profile": "p", "prompt": "x", "name": "a\u{0}b" } })),
            "`arguments.name` holds a NUL character, which a fire's launch cannot pass",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "tool": "team", "worktree": "w",
                            "arguments": { "team": "t#fix", "prompt": "x" } })),
            "`arguments.team` cannot include `#lane`; pass top-level `worktree` instead",
        ),
        (
            BlockName::Schedule,
            booking(json!({ "tool": "team", "worktree": "w",
                            "arguments": { "team": "t", "prompt": "x", "from_pr": "42" } })),
            "`arguments`",
        ),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(name, object, _)| {
            (
                by_name(*name, object.clone(), Caller::Tool),
                by_name(*name, object.clone(), Caller::Script),
            )
        })
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(_, _, refusal)| (Some((*refusal).to_owned()), Some((*refusal).to_owned())))
        .collect();
    assert_eq!(got, want);
    let hyphen_prompts: Vec<_> = ["-w now", "--neon", "- Review the changes"]
        .into_iter()
        .flat_map(|prompt| {
            [
                (
                    "agent",
                    prompt,
                    booking(json!({ "arguments": { "profile": "p", "prompt": prompt } })),
                ),
                (
                    "team",
                    prompt,
                    booking(json!({ "tool": "team", "worktree": "w", "arguments": { "team": "t", "prompt": prompt } })),
                ),
            ]
        })
        .map(|(tool, prompt, object)| {
            (
                tool,
                prompt,
                by_name(BlockName::Schedule, object.clone(), Caller::Tool),
                by_name(BlockName::Schedule, object, Caller::Script),
            )
        })
        .collect();
    let want_ok: Vec<_> = hyphen_prompts
        .iter()
        .map(|(tool, prompt, _, _)| (*tool, *prompt, None, None))
        .collect();
    assert_eq!(hyphen_prompts, want_ok);
}

#[test]
fn a_booking_parses_its_carried_block_as_a_fresh_start() {
    let object = json!({ "name": "n", "trigger": "cron", "value": "0 9 * * *", "tool": "workflow",
                         "worktree": "pr-1", "arguments": { "name": "land", "detach": true } });
    assert_eq!(refusal::<Schedule>(object, Caller::Script), None);
}

#[test]
fn a_booking_takes_what_the_loop_scheduler_takes() {
    let booking = |trigger: &str, value: &str, extra: Value| {
        let mut object = json!({ "name": "n", "trigger": trigger, "value": value, "tool": "agent",
                                 "arguments": { "profile": "p", "prompt": "x" } });
        for (field, value) in extra.as_object().expect("an object of extra fields") {
            object = with(object, field, value.clone());
        }
        object
    };
    let past_a_year = [
        booking("at", "400d", json!({})),
        booking("when", "ci=passed", json!({ "for": "400d" })),
    ];
    let got: Vec<_> = past_a_year
        .iter()
        .map(|object| {
            (
                refusal::<Schedule>(object.clone(), Caller::Tool),
                refusal::<Schedule>(object.clone(), Caller::Script),
            )
        })
        .collect();
    assert_eq!(got, vec![(None, None); 2]);

    // Both callers take `name` in workflow booking arguments; `Caller::Tool` defers workflow
    // argument parsing to the catalog / book-time parser, while `Caller::Script` refuses `source`.
    let named_workflow = json!({ "name": "n", "trigger": "cron", "value": "0 9 * * *",
                                 "tool": "workflow", "arguments": { "name": "held" } });
    let old_workflow = json!({ "name": "n", "trigger": "cron", "value": "0 9 * * *",
                               "tool": "workflow", "arguments": { "source": "name", "value": "held" } });
    assert_eq!(
        (
            refusal::<Schedule>(named_workflow.clone(), Caller::Tool),
            refusal::<Schedule>(named_workflow, Caller::Script),
            refusal::<Schedule>(old_workflow.clone(), Caller::Tool),
            refusal::<Schedule>(old_workflow, Caller::Script),
        ),
        (None, None, None, Some("`arguments`".to_owned()))
    );
}

#[test]
fn the_digest_hashes_the_block_name_and_the_object_with_sorted_keys() {
    let object = json!({ "command": "check", "input": { "zeta": "ok", "alpha": ["b", "a"] } });
    let canonical = r#"shell
{"command":"check","input":{"alpha":["b","a"],"zeta":"ok"}}"#;
    let want = hex::encode(Sha256::digest(canonical.as_bytes()));
    let got = digest(BlockName::Shell, &object);
    assert_eq!(
        (got.clone(), got == digest(BlockName::Team, &object)),
        (want, false)
    );
}

#[test]
fn the_types_print_every_field_a_script_may_pass() {
    fn missing<B: Block>(text: &str) -> Vec<String> {
        let schema = schema::<B>();
        schema
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|properties| properties.keys())
            .filter(|field| !B::SCRIPT_REFUSED.contains(&field.as_str()))
            .filter(|field| {
                !text.contains(&format!("  {field}:")) && !text.contains(&format!("  {field}?:"))
            })
            .map(|field| format!("{}.{field}", B::NAME.as_str()))
            .collect()
    }
    let text = typescript();
    let workflow_decl = text
        .split("type Workflow = ")
        .nth(1)
        .and_then(|rest| rest.split("\n};").next())
        .expect("Workflow type alias in typescript()");
    let mut missed = missing::<Agent>(&text);
    missed.extend(missing::<Team>(&text));
    missed.extend(missing::<Shell>(&text));
    missed.extend(missing::<Watch>(&text));
    missed.extend(missing::<Workflow>(workflow_decl));
    missed.extend(missing::<Schedule>(&text));
    missed.extend(missing::<Now>(&text));
    let declared = [
        BlockName::Agent,
        BlockName::Team,
        BlockName::Shell,
        BlockName::Watch,
        BlockName::Workflow,
        BlockName::Schedule,
        BlockName::Now,
        BlockName::Sleep,
    ]
    .iter()
    .filter(|name| !text.contains(&format!("declare function {}(", name.as_str())))
    .count();
    assert_eq!(
        (
            missed,
            declared,
            text.contains("declare function sleep(duration: string): Promise<null>;"),
            text.contains("interface Failure extends Error")
        ),
        (Vec::<String>::new(), 0, true, true)
    );
}

#[test]
fn the_types_hide_the_fields_a_script_may_not_pass() {
    let text = typescript();
    let shell = text
        .split("interface Shell ")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .unwrap_or_default();
    assert_eq!(
        (
            shell.contains("check_in"),
            shell.contains("  on?:"),
            shell.contains("command:")
        ),
        (false, false, true),
        "{shell}"
    );
    for (block, object) in [
        (
            "Agent",
            json!({"profile": "worker", "prompt": "go", "report": true}),
        ),
        (
            "Team",
            json!({"team": "forge", "prompt": "go", "worktree": "w", "report": true}),
        ),
    ] {
        let iface = text
            .split(&format!("interface {block} "))
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .unwrap_or_default();
        assert!(
            !iface.contains("  report?:") && !iface.contains("  report:"),
            "{block} types leaked report:\n{iface}"
        );
        match block {
            "Agent" => {
                assert!(parse::<Agent>(object.clone(), Caller::Tool).is_ok());
                let err = parse::<Agent>(object, Caller::Script).unwrap_err();
                assert!(err.contains("`report`"), "{err}");
            }
            "Team" => {
                assert!(parse::<Team>(object.clone(), Caller::Tool).is_ok());
                let err = parse::<Team>(object, Caller::Script).unwrap_err();
                assert!(err.contains("`report`"), "{err}");
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn the_types_are_stable() {
    insta::assert_snapshot!(typescript());
}

#[test]
fn an_answer_template_follows_the_result_its_call_gives() {
    let answer = "{ outcome: 'none' | 'rule', notes: string[], reason?: string }";
    assert_eq!(
        [
            template(BlockName::Shell, &json!({ "command": "true" })),
            template(
                BlockName::Agent,
                &json!({ "profile": "judge", "prompt": "Rule." })
            ),
            template(
                BlockName::Agent,
                &json!({ "profile": "judge", "prompt": "Rule.", "schema": null })
            ),
            template(
                BlockName::Agent,
                &json!({ "profile": "judge", "prompt": "Rule.", "schema": answer })
            ),
            template(
                BlockName::Team,
                &json!({ "team": "feature", "prompt": "Build." })
            ),
            template(
                BlockName::Watch,
                &json!({ "when": "pr=merged || ci[main]=failed" })
            ),
            template(BlockName::Schedule, &json!({ "name": "triage" })),
            template(BlockName::Now, &json!({})),
            template(BlockName::Sleep, &json!({ "for": "15m" })),
        ],
        [
            json!({ "code": 0, "stdout": "", "output": "" }),
            json!({ "report": "", "handle": "" }),
            json!({ "report": "", "handle": "" }),
            json!({ "outcome": "none", "notes": [] }),
            json!({ "report": "" }),
            json!({ "readings": { "ci[main]": null, "pr": null } }),
            json!({ "id": "" }),
            json!(0),
            json!(null),
        ]
    );
}

#[test]
fn a_block_that_is_not_an_object_is_refused_before_its_fields_are_read() {
    let positional = json!(["true", null, null, "fail", null, null, null]);
    assert_eq!(
        [
            parse::<Shell>(positional.clone(), Caller::Script).err(),
            parse::<Shell>(positional, Caller::Tool).err(),
            parse::<Watch>(json!(["pr=merged"]), Caller::Script).err(),
            parse::<Agent>(json!("judge"), Caller::Script).err(),
        ],
        [
            Some("a `shell` block is one object of named fields".to_owned()),
            Some("a `shell` block is one object of named fields".to_owned()),
            Some("a `watch` block is one object of named fields".to_owned()),
            Some("a `agent` block is one object of named fields".to_owned()),
        ]
    );
}

#[test]
fn a_blank_name_cron_or_condition_is_refused() {
    let (_, booking, _) = minimal().remove(5);
    assert_eq!(
        [
            refusal::<Schedule>(with(booking.clone(), "name", json!(" ")), Caller::Script),
            refusal::<Schedule>(with(booking, "value", json!(" ")), Caller::Tool),
            refusal::<Watch>(json!({ "when": " " }), Caller::Script),
        ],
        [
            Some("`name` is blank".to_owned()),
            Some("`value` is blank".to_owned()),
            Some("`when` is blank".to_owned()),
        ]
    );
}

#[test]
fn the_types_print_no_value_a_script_is_always_refused() {
    let text = typescript();
    let workflow = text
        .split("type Workflow = ")
        .nth(1)
        .and_then(|rest| rest.split("\n};").next())
        .unwrap_or_default();
    assert!(
        workflow.contains("name: string;\n      path?: never;\n      script?: never;")
            && workflow.contains("path: string;\n      name?: never;\n      script?: never;")
            && workflow.contains("script: string;\n      name?: never;\n      path?: never;")
            && !workflow.contains("source:")
            && !workflow.contains("value:")
            && !workflow.contains("worktree")
            && !workflow.contains("max_launches")
            && !workflow.contains("detach"),
        "{workflow}"
    );
}

#[test]
fn workflow_requires_exactly_one_of_name_path_or_script_and_refuses_source() {
    let exactly_one = "give exactly one of `name`, `path`, or `script`";
    let expected_fields = "expected one of `name`, `path`, `script`, `args`, `worktree`, `cwd`, \
                           `timeout`, `max_launches`, `give_up`, `skip_capacity`, `detach`";
    let cases: Vec<(&str, Value, Option<String>)> = vec![
        ("name only", json!({ "name": "land" }), None),
        ("path only", json!({ "path": "child.js" }), None),
        (
            "script only",
            json!({ "script": "export default () => 1" }),
            None,
        ),
        ("none", json!({}), Some(exactly_one.to_owned())),
        (
            "name and path",
            json!({ "name": "land", "path": "child.js" }),
            Some(exactly_one.to_owned()),
        ),
        (
            "name and script",
            json!({ "name": "land", "script": "export default () => 1" }),
            Some(exactly_one.to_owned()),
        ),
        (
            "path and script",
            json!({ "path": "child.js", "script": "export default () => 1" }),
            Some(exactly_one.to_owned()),
        ),
        (
            "all three",
            json!({ "name": "land", "path": "child.js", "script": "export default () => 1" }),
            Some(exactly_one.to_owned()),
        ),
        (
            "old source object",
            json!({ "source": "name", "value": "land" }),
            Some(format!("unknown field `source`, {expected_fields}")),
        ),
        (
            "old value only",
            json!({ "value": "land" }),
            Some(format!("unknown field `value`, {expected_fields}")),
        ),
        (
            "blank name",
            json!({ "name": " " }),
            Some("`name` is blank".to_owned()),
        ),
        (
            "blank path",
            json!({ "path": " " }),
            Some("`path` is blank".to_owned()),
        ),
        (
            "blank script",
            json!({ "script": " " }),
            Some("`script` is blank".to_owned()),
        ),
        (
            "path in name",
            json!({ "name": "a/b" }),
            Some(
                "`name` is an installed workflow's name, not a path; pass `path` instead"
                    .to_owned(),
            ),
        ),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(label, object, _)| {
            (
                *label,
                parse::<Workflow>(object.clone(), Caller::Script).err(),
                parse::<Workflow>(object.clone(), Caller::Tool).err(),
            )
        })
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(label, _, expected)| (*label, expected.clone(), expected.clone()))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn script_workflow_booking_accepts_name_and_refuses_source_and_multi_target() {
    let book = |arguments: Value| {
        json!({
            "name": "nightly",
            "trigger": "cron",
            "value": "0 9 * * *",
            "tool": "workflow",
            "arguments": arguments,
        })
    };
    let cases = [
        (
            "name with script fields",
            book(json!({ "name": "land", "give_up": "18:00", "skip_capacity": true })),
        ),
        (
            "old source object",
            book(json!({ "source": "name", "value": "land" })),
        ),
        ("path target", book(json!({ "path": "child.js" }))),
        (
            "script target",
            book(json!({ "script": "export default () => 1" })),
        ),
        (
            "two targets",
            book(json!({ "name": "land", "path": "child.js" })),
        ),
        ("no target", book(json!({}))),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(label, object)| {
            (
                *label,
                parse::<Schedule>(object.clone(), Caller::Script).err(),
            )
        })
        .collect();
    let want = vec![
        ("name with script fields", None),
        (
            "old source object",
            Some(
                "`arguments`: unknown field `source`, expected one of `name`, `path`, `script`, \
                 `args`, `cwd`, `timeout`, `max_launches`, `give_up`, `skip_capacity`, `detach`"
                    .to_owned(),
            ),
        ),
        (
            "path target",
            Some("`arguments.path`: a booked workflow takes an installed `name`".to_owned()),
        ),
        (
            "script target",
            Some("`arguments.script`: a booked workflow takes an installed `name`".to_owned()),
        ),
        (
            "two targets",
            Some("`arguments`: give exactly one of `name`, `path`, or `script`".to_owned()),
        ),
        (
            "no target",
            Some("`arguments`: give exactly one of `name`, `path`, or `script`".to_owned()),
        ),
    ];
    assert_eq!(got, want);
}

#[test]
fn workflow_summary_derives_from_name_path_or_script_without_reading_source() {
    let cases = [
        ("name", json!({ "name": "review" }), "name review"),
        ("path", json!({ "path": "mid.js" }), "path mid.js"),
        (
            "script",
            json!({ "script": "export default () => 1" }),
            "script export default () => 1",
        ),
        (
            "old source ignored",
            json!({ "source": "name", "value": "review" }),
            "",
        ),
    ];
    let got: Vec<_> = cases
        .iter()
        .map(|(label, object, _)| (*label, summary(BlockName::Workflow, object)))
        .collect();
    let want: Vec<_> = cases
        .iter()
        .map(|(label, _, expected)| (*label, (*expected).to_owned()))
        .collect();
    assert_eq!(got, want);
}

#[test]
fn workflow_cwd_is_allowed_for_scripts_tools_and_bookings() {
    let call = json!({ "name": "child", "cwd": "sub" });
    assert_eq!(
        by_name(BlockName::Workflow, call.clone(), Caller::Script),
        None
    );
    assert_eq!(
        by_name(BlockName::Workflow, call, Caller::Tool),
        None,
        "Workflow.cwd must be allowed for Caller::Tool"
    );

    for raw in ["", "  "] {
        let blank = json!({ "name": "child", "cwd": raw });
        for caller in [Caller::Script, Caller::Tool] {
            assert_eq!(
                by_name(BlockName::Workflow, blank.clone(), caller),
                Some("`cwd` is blank".to_owned()),
                "blank Workflow.cwd ({raw:?}) must be refused for {caller:?}"
            );
        }
    }

    assert_eq!(
        by_name(
            BlockName::Workflow,
            json!({ "name": "child", "worktree": "w", "cwd": "sub" }),
            Caller::Tool,
        ),
        Some("give at most one of `worktree` and `cwd`".to_owned()),
    );

    let booking = json!({
        "name": "run-child",
        "trigger": "at",
        "value": "5m",
        "tool": "workflow",
        "arguments": { "name": "child", "cwd": "sub" }
    });
    assert!(
        parse::<Schedule>(booking, Caller::Script).is_ok(),
        "schedule booking workflow with cwd must be allowed"
    );

    let conflict = json!({
        "name": "run-child",
        "trigger": "at",
        "value": "5m",
        "worktree": "w",
        "tool": "workflow",
        "arguments": { "name": "child", "cwd": "sub" }
    });
    assert_eq!(
        parse::<Schedule>(conflict, Caller::Script).err(),
        Some(
            "`arguments` (with top-level `worktree`): give at most one of `worktree` and `cwd`"
                .to_owned()
        ),
    );

    let blank_booked = json!({
        "name": "run-child",
        "trigger": "at",
        "value": "5m",
        "tool": "workflow",
        "arguments": { "name": "child", "cwd": "" }
    });
    assert_eq!(
        parse::<Schedule>(blank_booked, Caller::Script).err(),
        Some("`arguments`: `cwd` is blank".to_owned()),
    );

    let nul_booked = json!({
        "name": "run-child",
        "trigger": "at",
        "value": "5m",
        "tool": "workflow",
        "arguments": { "name": "child", "cwd": "a\0b" }
    });
    let nul_err = parse::<Schedule>(nul_booked, Caller::Script)
        .expect_err("NUL in booked workflow cwd must be refused");
    assert!(
        nul_err.contains("`arguments.cwd`"),
        "expected NUL refusal naming arguments.cwd: {nul_err}"
    );

    let text = typescript();
    let workflow = text
        .split("type Workflow = ")
        .nth(1)
        .and_then(|rest| rest.split("\n};").next())
        .unwrap_or_default();
    assert!(
        workflow.contains("cwd?: string;"),
        "expected cwd on Workflow types:\n{workflow}"
    );
}

#[test]
fn agent_block_takes_model_effort_harness_and_refuses_retired_agent_in_script_and_booking() {
    let mut problems = Vec::new();
    let ts = typescript();
    let iface = ts
        .split("interface Agent ")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .unwrap_or_default();
    for want in [
        "  model?: string;",
        "  effort?: string;",
        "  harness?: string;",
    ] {
        if !iface.contains(want) {
            problems.push(format!("interface Agent missing {want:?}"));
        }
    }
    if iface.contains("  agent?:") || iface.contains("  agent:") {
        problems.push("interface Agent still exposes `agent`".to_owned());
    }

    let valid = json!({
        "profile": "worker",
        "prompt": "go",
        "model": "opus",
        "effort": "high",
        "harness": "pi",
    });
    for caller in [Caller::Script, Caller::Tool] {
        if let Err(err) = parse::<Agent>(valid.clone(), caller) {
            problems.push(format!("valid Agent rejected for {caller:?}: {err}"));
        }
    }

    for (label, val) in [
        ("string", json!("codex")),
        ("null", json!(null)),
        ("number", json!(7)),
    ] {
        let obj = json!({"profile": "worker", "prompt": "go", "agent": val});
        for caller in [Caller::Script, Caller::Tool] {
            match parse::<Agent>(obj.clone(), caller) {
                Ok(_) => problems.push(format!("Agent accepted agent={label} for {caller:?}")),
                Err(err)
                    if !err.contains("`harness` with `model`")
                        || !err.contains("a harness needs a model")
                        || err.contains("unknown field") =>
                {
                    problems.push(format!(
                        "Agent agent={label} ({caller:?}) unexpected err: {err:?}"
                    ));
                }
                Err(_) => {}
            }
        }
        let booked = json!({
            "name": "n",
            "trigger": "at",
            "value": "5m",
            "tool": "agent",
            "arguments": obj,
        });
        match parse::<Schedule>(booked, Caller::Script) {
            Ok(_) => problems.push(format!("booked Schedule accepted agent={label}")),
            Err(err)
                if !err.contains("`harness` with `model`")
                    || !err.contains("a harness needs a model")
                    || err.contains("unknown field") =>
            {
                problems.push(format!(
                    "booked Schedule agent={label} unexpected err: {err:?}"
                ));
            }
            Err(_) => {}
        }
    }

    for field in ["model", "effort", "harness"] {
        let booked = json!({
            "name": "n",
            "trigger": "at",
            "value": "5m",
            "tool": "agent",
            "arguments": {"profile": "worker", "prompt": "go", field: "a\0b"},
        });
        match parse::<Schedule>(booked, Caller::Script) {
            Ok(_) => problems.push(format!("booked Schedule accepted NUL in {field}")),
            Err(err) if !err.contains(&format!("arguments.{field}")) => {
                problems.push(format!("booked Schedule NUL in {field}: {err:?}"));
            }
            Err(_) => {}
        }
    }

    assert_eq!(problems, Vec::<String>::new());
}
